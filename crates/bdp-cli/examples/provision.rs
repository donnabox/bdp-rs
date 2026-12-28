//! Offline, no connection. With two operands emit the candidate catalog for
//! independent approval. With an additional approved digest emit a complete
//! psql transaction, to be run from the checkout root on a new database.
use anyhow::{Result, ensure};
use bdp_protocol::rc811::catalog::protected::protected;

fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    ensure!(
        matches!(args.len(), 2 | 3),
        "expected documents directory, extension digest and optional approved catalog digest"
    );
    let c = bdp_cli::workspace::open::documents(args[0].as_ref(), &args[1])?;
    let Some(expected) = args.get(2) else {
        serde_json::to_writer(std::io::stdout().lock(), c.points())?;
        return Ok(());
    };
    ensure!(expected == c.fingerprint(), "unapproved installation");
    let rows: Vec<_> = c.points().values().filter(|r| protected(r)).collect();
    ensure!(rows.len() == 6, "incomplete installation");
    // Only lower-case hex crosses the SQL boundary. One statement assigns
    // the transaction and creation time to the entire ordered prefix.
    let encoded: String = serde_json::to_vec(&rows)?
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    println!(
        r#"\set ON_ERROR_STOP 1
begin;
\i crates/bdp-postgres/new-service.sql
insert into bdp_installations select scope,epoch,'{expected}' from bdp_server_identity;
with installation as materialized (select gen_random_uuid()::text as tx)
insert into resources
    (scope,id,rev,category,kind,type_id,properties,op,provenance,transaction,created_at)
select 'bdp', r#>>'{{id,id}}',r#>>'{{id,rev}}','bead',r->>'type',r->>'authority',r->'body',
       'create','{{"inception":"create","principals":[]}}'::jsonb,tx,now()
from installation cross join jsonb_array_elements(
    convert_from(decode('{encoded}','hex'),'UTF8')::jsonb) with ordinality as records(r,pos)
order by pos;
commit;
select epoch from bdp_server_identity;"#
    );
    Ok(())
}
