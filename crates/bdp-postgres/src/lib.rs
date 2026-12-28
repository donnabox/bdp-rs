//! Postgres-backed BDP scope — the event-sourced store.
//!
//! The `resources` append-only revision log is the source of truth; `edges` is a materialized
//! projection of every ref-property; a transaction = an atomic log-append + projection update;
//! the changefeed IS the log tailed by a cursor. See `migrations/0001_init.sql`.
//!
//! Wired so far: `get` (point read), `create` / `put` / `delete` / `apply` (the write path over
//! the append-log, atomic per `apply`). `patch`, `list`, `changes`, edge re-derivation and the
//! acyclicity check are the next increment.

use std::collections::BTreeSet;

pub mod restore;
pub mod history;
mod binding;
pub mod prepared;
pub mod positions;

use bdp_primitives::*;
use bytes::Bytes;
use tokio_postgres::error::SqlState;
use tokio_postgres::{Client, NoTls};
use uuid::Uuid;

/// A backend error, WITH its cause chain.
///
/// `tokio_postgres::Error`'s own `Display` is the bare string `"db error"` — the server's message
/// ("syntax error at or near …", the position, the failing construct) lives in the `DbError` it
/// wraps as a `source`. Mapping with `to_string()` alone therefore discarded every detail postgres
/// sent back, and a failing query surfaced as `Backend("db error")`: enough to know something broke
/// and nothing about what, on the one backend whose predicates are generated SQL rather than Rust.
///
/// This cost real time before it got fixed — a generated-SQL defect reported as `Backend("db
/// error")` has to be re-derived by reading the generator, which is exactly the work the server
/// already did and told us about.
fn be<E: std::error::Error>(e: E) -> BdpError {
    let mut msg = e.to_string();
    let mut src = e.source();
    while let Some(cause) = src {
        msg.push_str(": ");
        msg.push_str(&cause.to_string());
        src = cause.source();
    }
    BdpError::Backend(msg)
}

/// An opened, postgres-backed BDP scope, bound to one scope name.
pub struct PgScope<C = Client> {
    client: C,
    common: bool,
    // Dedicated write connection. Readers must never join an in-flight transaction.
    importing: bool,
    changed: bool,
    writer: Option<tokio::sync::Mutex<Client>>,
    scope_name: String,
    traced: bool,
}

/// Traversal direction — the SQL pivot: forward follows from->to, reverse to->from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Direction {
    Forward,
    Reverse,
}

struct Head {
    rev: String,
    op: String,
    created_at: String,
    kind: String,
}

impl PgScope {
    pub fn with_common_packages(mut self, enabled: bool) -> Self {
        self.common = enabled;
        self
    }

    /// Opt in to an epoch for a dedicated change log. Legacy connect and
    /// migration paths do not install this table. A new database must use
    /// a new epoch when the original log is not retained.
    pub async fn prepare_change_log(&mut self) -> Result<(), BdpError> {
        let tx = self.client.transaction().await.map_err(be)?;
        tx.batch_execute("select pg_advisory_xact_lock(623, 1)").await.map_err(be)?;
        tx.batch_execute("create table if not exists bdp_change_epochs (
            scope text primary key, epoch text not null)").await.map_err(be)?;
        tx.execute("insert into bdp_change_epochs(scope, epoch) values ($1,$2)
            on conflict (scope) do nothing", &[&self.scope_name, &Uuid::new_v4().to_string()])
            .await.map_err(be)?;
        tx.commit().await.map_err(be)
    }

    /// Return the epoch and records from one SQL snapshot. Call only for a
    /// Changes-enabled scope. Missing epoch state must fail the entire cut.
    pub async fn export_with_epoch(&self, filter: &Filter, selector: Option<&Selector>, revisions: bool, page: Page)
        -> Result<(String, BdpResult<Vec<ExportRecord>>), BdpError> {
        let (epoch, records) = self.export_cut(filter, selector, revisions, page, true).await?;
        let epoch = epoch.filter(|value| !value.is_empty())
            .ok_or_else(|| BdpError::Backend("missing change epoch".into()))?;
        Ok((epoch, records))
    }

    async fn export_cut(&self, filter: &Filter, selector: Option<&Selector>, revisions: bool, page: Page, include_epoch: bool)
        -> Result<(Option<String>, BdpResult<Vec<ExportRecord>>), BdpError> {
        // rc2 REJECTS `from` ON EXPORT (`a61a499e`, core.lumen#export): "`export` honors only
        // `after`, `limit` and `format` of `request`; `request.filter`, `request.select` and
        // `request.from` are rejected `400` — filtering and projection are the op's own
        // `where`/`select`, and a snapshot resumes by cut `Cursor`, not a fresh ordinal."
        //
        // An ordinal is the wrong coordinate for a snapshot: the cut is a Cursor, and an ordinal
        // handed to a snapshot read would resume against a position in a different ordering from
        // the one the cut fixed. Refused rather than ignored, and refused AT THE TRAIT so the
        // answer does not depend on the transport — the bdp-rs#5 lesson, applied before it can
        // become another instance.
        // `from` IS PULL-ONLY (#470). Was a hand-rolled refusal here at `Unprocessable` (wire
        // `malformed-request`); the shared helper puts it at `invalid-parameter` and applies the
        // same rule to `list` and `revisions`, which did NOT refuse it.
        page.reject_from("export")?;
        let scope = self.scope_name.clone();
        filter.validate_roots()?;
        let (filtered, projected) = export_projection(filter, selector, revisions)?;
        // THEN the capability: a selector is REFUSED, not ignored. This scope advertises
        // `selector: false`, and an ignored `select` would make the `projected` label above assert a
        // projection that never happened. Mirrors what `changes` already does.
        reject_unsupported_selector(SelectorSite::Export, selector, &self.capabilities())?;
        // One statement gives the rows and feed watermark the same MVCC snapshot.
        // The left join preserves the position even for an empty selection.
        let mut params = vec![scope.clone()];
        let selection = if revisions {
            "select * from resources where scope=$1".to_string()
        } else {
            let mut predicates = String::new();
            for cond in &filter.0 {
                predicates.push_str(" and ");
                predicates.push_str(&list_condition_sql(cond, &mut params)?);
            }
            if let Some(c) = &page.after {
                params.push(String::from_utf8_lossy(&c.0).to_string());
                predicates.push_str(&format!(" and id > ${}", params.len()));
            }
            let limit = page.limit.map(|n| format!(" limit {n}")).unwrap_or_default();
            format!("select * from (select distinct on (id) * from resources where scope=$1
                     order by id, ordinal desc) heads where op <> 'delete'{predicates} order by id{limit}")
        };
        let epoch = if include_epoch {
            "(select epoch from bdp_change_epochs where scope=$1)"
        } else {
            "null::text"
        };
        let sql = format!("with watermark as (
                select greatest(coalesce((select max(ordinal) from resources where scope=$1),0),
                                coalesce((select max(ordinal) from bdp_call_frames where scope=$1),0)) as position
            ), selected as ({selection})
            select {ENVELOPE_COLS}, id, watermark.position, {epoch} as log_epoch from watermark left join selected on true
            order by id, ordinal");
        let args: Vec<&(dyn tokio_postgres::types::ToSql + Sync)> =
            params.iter().map(|s| s as &(dyn tokio_postgres::types::ToSql + Sync)).collect();
        let rows = self.client.query(&sql, &args).await.map_err(be)?;
        let position = rows[0].get::<_,i64>(12) as u64;
        let mut out = vec![ExportRecord::Begin(ExportBegin {
            cursor: Cursor(Bytes::from(position.to_string())),
            change_ordinal: Some(position), filtered, projected,
        })];
        let scope = Scope::Named(ScopeName(scope.into()));
        for row in &rows {
            if let Some(id) = row.get::<_,Option<String>>(11) {
                out.push(ExportRecord::Record(resource_from_row(&scope, &Id(id.into()), row)));
            }
        }
        let count = (out.len()-1) as u64;
        out.push(ExportRecord::End(ExportEnd { count }));
        let epoch: Option<String> = rows[0].get("log_epoch");
        Ok((epoch, BdpResult::ok(out)))
    }

    /// Connect and bind to `scope_name`. Spawns the connection driver on the current runtime.
    pub async fn connect(conn: &str, scope_name: impl Into<String>) -> Result<Self, BdpError> {
        let mut me = Self::sessions(conn, scope_name.into()).await?;
        if me.writer.as_mut().unwrap().get_mut().query_one("select to_regclass('public.bdp_server_identity') is not null", &[]).await.map_err(be)?.get::<_, bool>(0) {
            return Err(BdpError::Backend("dedicated service database requires verified admission".into()));
        }
        me.migrate().await?;
        Ok(me)
    }

    async fn sessions(conn: &str, scope_name: String) -> Result<Self, BdpError> {
        let (client, connection) = tokio_postgres::connect(conn, NoTls).await.map_err(be)?;
        tokio::spawn(async move {
            let _ = connection.await;
        });
        let (writer, driver) = tokio_postgres::connect(conn, NoTls).await.map_err(be)?;
        tokio::spawn(async move { let _ = driver.await; });
        for connection in [&client, &writer] {
            connection.batch_execute("set time zone 'UTC'; set datestyle to ISO, YMD").await.map_err(be)?;
        }
        let me = Self { traced: false, common: false, importing: false, changed: false, client, scope_name, writer: Some(tokio::sync::Mutex::new(writer)) };
        Ok(me)
    }

    /// Apply the embedded schema migrations. Every statement is `if not exists`, so this is
    /// idempotent and safe to run on each connect; it keeps a checkout self-sufficient against a
    /// bare database instead of relying on the schema having been loaded out of band.
    async fn migrate(&mut self) -> Result<(), BdpError> {
        // Concurrent CREATE TABLE IF NOT EXISTS can still race on pg_type.
        let tx = self.client.transaction().await.map_err(be)?;
        tx.batch_execute("select pg_advisory_xact_lock(623, 1)").await.map_err(be)?;
        // Independent of BDP_HOME. Never run a legacy migration on a
        // provisioned service database, even after configuration loss.
        if tx.query_one("select to_regclass('public.bdp_server_identity') is not null", &[]).await.map_err(be)?.get::<_, bool>(0) {
            return Err(BdpError::Backend("dedicated service database requires verified admission".into()));
        }
        for sql in [
            include_str!("../migrations/0001_init.sql"),
            include_str!("../migrations/0002_rel_as_resource.sql"),
            include_str!("../migrations/0003_call_frames.sql"),
            include_str!("../migrations/0004_call_replay.sql"),
        ] {
            tx.batch_execute(sql).await.map_err(be)?;
        }
        tx.commit().await.map_err(be)
    }

    /// Serialize guard checks with their effects even across independent service processes.
    /// Transaction drop rolls back a canceled task before the connection is reused.
    async fn commit(&self, writes: &[Write], importing: bool) -> Result<(Vec<ResourceId>, Option<Transaction>), BdpError> {
        let mut writer = self.writer.as_ref().unwrap().lock().await;
        let tx = writer.transaction().await.map_err(be)?;
        tx.query_one("select pg_advisory_xact_lock(hashtextextended($1, 623))", &[&self.scope_name]).await.map_err(be)?;
        let mut scoped = PgScope { traced: self.traced, common: self.common, importing, changed: false, client: tx, scope_name: self.scope_name.clone(), writer: None };
        let txn = Uuid::new_v4().to_string();
        let mut out = Vec::with_capacity(writes.len());
        for w in writes {
            out.push(scoped.apply_one(w, &txn, EdgeMode::Native).await?);
        }
        scoped.client.commit().await.map_err(be)?;
        Ok((out, scoped.changed.then(|| Transaction(txn.into()))))
    }
}

impl<C: tokio_postgres::GenericClient + Sync> PgScope<C> {
    async fn common_snapshot(&self) -> Result<bdp_common::Snapshot, BdpError> {
        let sql = format!("with current as (select distinct on (id) * from resources
            where scope=$1 order by id, ordinal desc)
            select {ENVELOPE_COLS}, id from current where op <> 'delete' order by id");
        let rows = self.client.query(&sql, &[&self.scope_name]).await.map_err(be)?;
        bdp_common::Snapshot::new(rows.iter().map(|r| {
            resource_from_row(&Scope::This, &Id(r.get::<_, String>(11).into()), r)
        }).collect(), true)
    }

    fn scope_str(&self, s: &Scope) -> String {
        match s {
            Scope::This => self.scope_name.clone(),
            Scope::Web => "WEB".to_string(),
            Scope::Named(n) => n.0.to_string(),
        }
    }

    async fn read_core_revision(&self, id: &Id, rev: &str) -> Result<Resource, BdpError> {
        let row = self.client.query_one(
            &format!("select {ENVELOPE_COLS} from resources where scope=$1 and id=$2 and rev=$3"),
            &[&self.scope_name, &id.0.as_ref(), &rev],
        ).await.map_err(be)?;
        Ok(resource_from_row(&Scope::This, id, &row))
    }

    async fn head(&self, scope: &str, id: &str) -> Result<Option<Head>, BdpError> {
        let row = self
            .client
            .query_opt(
                "select rev, op, created_at::text, kind from resources \
                 where scope=$1 and id=$2 order by ordinal desc limit 1",
                &[&scope, &id],
            )
            .await
            .map_err(be)?;
        Ok(row.map(|r| Head { rev: r.get(0), op: r.get(1), created_at: r.get(2), kind: r.get(3) }))
    }

    /// Whether writing this state over the current revision would change nothing. A write that
    /// changes nothing mints no revision and no event (core.lumen#Rev, bdp#816).
    async fn state_unchanged(
        &self,
        scope: &str,
        id: &str,
        kind: &str,
        authority: (Option<&str>, Option<&str>),
        body: &str,
        metadata: &str,
    ) -> Result<bool, BdpError> {
        let row = self
            .client
            .query_one(
                "select kind, type_scope, type_id, properties::text, metadata::text from resources \
                 where scope=$1 and id=$2 order by ordinal desc limit 1",
                &[&scope, &id],
            )
            .await
            .map_err(be)?;
        let cur_kind: String = row.get(0);
        let cur_scope: Option<String> = row.get(1);
        let cur_id: Option<String> = row.get(2);
        let cur_body: Option<String> = row.get(3);
        let cur_meta: Option<String> = row.get(4);
        Ok(cur_kind == kind
            && (cur_scope.as_deref(), cur_id.as_deref()) == authority
            && bdp_jsonpatch::json_text_equal(cur_body.as_deref().unwrap_or("{}"), body)
            && bdp_jsonpatch::json_text_equal(cur_meta.as_deref().unwrap_or("{}"), metadata))
    }

    /// Re-derive the holder's edge rows in the SAME transaction as its revision append (model §5),
    /// then run the family-scoped acyclicity reachability check (model §6). Delete-then-insert =
    /// the "current" projection. A uniqueness clash -> `Conflict(Uniqueness)`; a cycle ->
    /// `Conflict(Cycle)`. This is the advertised GRAPH capability, enforced on write.
    async fn replace_edges(&self, scope: &str, id: &str, rev: &str, edges: Vec<Edge>) -> Result<(), BdpError> {
        // Ownership depends on the previous shape. Remove both possible sets
        // even when the new body contributes no edges. Incident relationships
        // owned by other resources must survive an edit to their endpoint.
        self.client.execute(
            "delete from edges where scope=$1 and (edge_id=$2 or (edge_id is null and from_id=$2))",
            &[&scope, &id],
        ).await.map_err(be)?;
        let mut families: BTreeSet<(String, String)> = BTreeSet::new();
        for e in &edges {
            // A relationship's tail is its `source`; a holder's is the holder itself.
            let from_id: &str = e.from_id.as_deref().unwrap_or(id);
            let r = self
                .client
                .execute(
                    "insert into edges (scope,fromprop,from_id,to_scope,to_id,idx,family,rev,edge_id) \
                     values ($1,$2,$3,$4,$5,$6,$7,$8,$9)",
                    &[&scope, &e.fromprop, &from_id, &e.to_scope, &e.to_id, &e.idx, &e.family, &rev, &e.edge_id],
                )
                .await;
            if let Err(err) = r {
                if err.as_db_error().map(|d| d.code() == &SqlState::UNIQUE_VIOLATION).unwrap_or(false) {
                    return Err(BdpError::Conflict(ConstraintViolation::Uniqueness {
                        fromprop: e.fromprop.clone(),
                        to: ResourceId::head(scope_from_str(&e.to_scope), Id(e.to_id.clone().into())),
                    }));
                }
                return Err(be(err));
            }
            // The cycle origin is the adjacency's TAIL, not the resource we derived from: a
            // relationship's row starts at its `source`, so asking whether the relationship's own
            // id reaches itself would check a node that is not even in the graph.
            families.insert((e.family.clone(), from_id.to_string()));
        }
        for (fam, origin) in &families {
            if self.reaches_self(scope, origin, fam).await? {
                return Err(BdpError::Conflict(ConstraintViolation::Cycle {
                    family: fam.clone(),
                    from: ResourceId::head(Scope::Named(ScopeName(scope.into())), Id(origin.clone().into())),
                    to: ResourceId::head(Scope::Named(ScopeName(scope.into())), Id(origin.clone().into())),
                }));
            }
        }
        Ok(())
    }

    /// Breadth-first reachability over the indexed `edges` projection — the ONE traversal primitive
    /// `walk` and the acyclicity check both go through.
    ///
    /// This replaces the recursive CTE both used to run, which did not scale. A recursive CTE
    /// carries no global visited set: on a DAG where a node is reachable by K distinct paths its
    /// out-edges are re-expanded once per path, so the frontier explodes. Measured on the 0.2.2
    /// profiler: a 1200-node forward closure materialized **615,603** recursive rows for 1,199
    /// distinct results and touched 2.5M buffers (~1.2s), and N=2400 ran past 100s — super-linear,
    /// worse than quadratic. A path-array / `CYCLE` guard does NOT fix that; it only cuts cycles,
    /// not the diamond re-expansion, because each recursive branch sees only its own path.
    ///
    /// So the closure is iterative instead: one indexed probe per LEVEL over the whole frontier
    /// (`<col> = any($2)`), with the visited set held here. Round trips = the graph's diameter
    /// (small), and each node's out-edges are read at most once, so work is O(V+E) rather than
    /// O(paths). This also mirrors what the in-memory backend does, so the two cannot diverge.
    ///
    /// `depth` = None is the full transitive closure. The seed is NOT in the result unless the
    /// graph actually reaches back to it (which is exactly how a self-cycle is detected).
    async fn bfs_reach(
        &self,
        scope: &str,
        seed: &str,
        prop: &str,
        family: &str,
        direction: Direction,
        depth: Option<u32>,
    ) -> Result<BTreeSet<String>, BdpError> {
        // Forward follows source -> target; reverse pivots the same rows the other way.
        let (seed_col, want_col) = match direction {
            Direction::Forward => ("from_id", "to_id"),
            Direction::Reverse => ("to_id", "from_id"),
        };
        // `($3 = '' or …)` keeps one prepared shape whether or not a filter is supplied; the
        // (scope, family, from_id/to_id) indexes cover the family-filtered probe in both directions.
        let sql = format!(
            "select distinct {want_col} from edges \
               where scope = $1 and to_scope = scope and {seed_col} = any($2) \
                 and ($3 = '' or fromprop = $3) and ($4 = '' or family = $4)"
        );
        let mut visited: BTreeSet<String> = BTreeSet::new();
        let mut frontier: Vec<String> = vec![seed.to_string()];
        let mut hops: u32 = 0;
        while !frontier.is_empty() {
            if let Some(max) = depth {
                if hops >= max {
                    break;
                }
            }
            let rows = self
                .client
                .query(&sql, &[&scope, &frontier, &prop, &family])
                .await
                .map_err(be)?;
            let mut next: Vec<String> = Vec::new();
            for r in &rows {
                let node: String = r.get(0);
                // The visited set is what bounds the work: a node is expanded at most once,
                // however many paths reach it.
                if visited.insert(node.clone()) {
                    next.push(node);
                }
            }
            frontier = next;
            hops += 1;
        }
        Ok(visited)
    }

    /// Family-scoped reachability: can `id` reach itself following `family` edges? (A cycle.) The
    /// one constraint that is a graph query in the write path (model §6).
    ///
    /// NOTE (0.2.3, flagged not fixed): core.lumen narrows `acyclic` to a HOMOGENEOUS relationship
    /// graph — only the Issue->Issue subset can carry it. This check is still family-scoped over
    /// every edge in the family, which is broader than the spec licenses. Correct once the Types
    /// layer can tell us an edge type's endpoints; raised as an open spec question on endpoint
    /// narrowing rather than guessed at here.
    async fn reaches_self(&self, scope: &str, id: &str, family: &str) -> Result<bool, BdpError> {
        let seen = self.bfs_reach(scope, id, "", family, Direction::Forward, None).await?;
        Ok(seen.contains(id))
    }

    /// walk — the edges-backed traversal (the BDPAst walk-op lowering target). From `from`, follow
    /// the relationship (filtered by `prop` and/or `family`) in `direction`, up to `depth` hops
    /// (None = full transitive closure), returning the reachable ids.
    ///
    /// Forward pivots source->target, reverse target->source. Under 0.2.3 rel-as-resource a
    /// relationship resource contributes ONE adjacency row source->target, so this single-hop pivot
    /// is the real relationship step — it no longer needs a join through the edge resource.
    /// The walk stops at scope boundaries. See the private `bfs_reach` helper for why this
    /// is iterative rather than a recursive CTE.
    pub async fn walk(
        &self,
        from: &ResourceId,
        prop: Option<&str>,
        family: Option<&str>,
        direction: Direction,
        depth: Option<u32>,
    ) -> Result<Vec<ResourceId>, BdpError> {
        if prop.is_none() && family.is_none() {
            return Err(BdpError::Unprocessable("walk: prop or family required".into()));
        }
        let scope = self.scope_str(&from.scope);
        let reached = self
            .bfs_reach(
                &scope,
                &from.id.0.to_string(),
                prop.unwrap_or(""),
                family.unwrap_or(""),
                direction,
                depth,
            )
            .await?;
        Ok(reached
            .into_iter()
            .map(|n| ResourceId::head(Scope::Named(ScopeName(scope.clone().into())), Id(n.into())))
            .collect())
    }

    /// Test/inspection hook: the current derived edges for a holder as (fromprop, to_id, family).
    #[doc(hidden)]
    pub async fn edges_from(&self, id: &str) -> Result<Vec<(String, String, String)>, BdpError> {
        let scope = self.scope_name.clone();
        let rows = self
            .client
            .query(
                "select fromprop, to_id, family from edges where scope=$1 and from_id=$2 order by fromprop, to_id",
                &[&scope, &id],
            )
            .await
            .map_err(be)?;
        Ok(rows.iter().map(|r| (r.get(0), r.get(1), r.get(2))).collect())
    }

    #[allow(clippy::too_many_arguments)]
    async fn insert(
        &mut self,
        scope: &str,
        id: &str,
        rev: &str,
        kind: &str,
        type_scope: Option<&str>,
        type_id: Option<&str>,
        properties: Option<&str>,
        metadata: Option<&str>,
        op: &str,
        provenance: &str,
        prev_rev: Option<&str>,
        transaction: &str,
        created_at: Option<&str>,
    ) -> Result<(), BdpError> {
        self.changed = true;
        self.client
            .execute(
                "insert into resources \
                 (scope,id,rev,category,kind,type_scope,type_id,properties,metadata,op,provenance,prev_rev,transaction,created_at) \
                 values ($1,$2,$3,'bead',$4,$5,$6,$7::text::jsonb,$8::text::jsonb,$9, \
                   $10::text::jsonb || jsonb_build_object('inception', case \
                     when $14 then 'import' when $9 in ('create','revive') then $9 \
                     else coalesce((select provenance->>'inception' from resources \
                                    where scope=$1 and id=$2 and rev=$11), 'unknown') end), $11,$12, coalesce($13::text::timestamptz, now()))",
                &[&scope, &id, &rev, &kind, &type_scope, &type_id, &properties, &metadata, &op, &provenance, &prev_rev, &transaction, &created_at, &self.importing],
            )
            .await
            .map_err(be)?;
        Ok(())
    }

    /// The 0.2.3 write guards, evaluated against the current in-transaction head. Guards are
    /// preconditions: a failing guard makes no change at all.
    ///
    /// `if_revision` is optimistic concurrency — a stale rev, or an If-Match against an id that is
    /// not there, faults `RevisionMismatch` (412). `precondition` is a STATE guard in the same
    /// flat-AND `Filter` grammar `list` uses, and it is lowered through `list_condition_sql` — the
    /// SAME lowering `list` itself uses — so the guard cannot diverge from list semantics.
    /// (`if_absent` is put-only and is handled at that call site.)
    async fn check_guards(
        &self,
        scope: &str,
        id_s: &str,
        target: &ResourceId,
        head_rev: Option<&str>,
        guards: &Guards,
    ) -> Result<(), BdpError> {
        if guards.if_present && head_rev.is_none() {
            return Err(BdpError::PreconditionFailed { id: target.clone(), detail: "If-Match requires a current resource".into() });
        }
        if let Some(want) = &guards.if_revision {
            match head_rev {
                Some(cur) if want.0.as_ref() == cur => {}
                Some(cur) => {
                    return Err(BdpError::RevisionMismatch {
                        id: target.clone(),
                        expected: want.clone(),
                        found: Some(Rev(cur.into())),
                    })
                }
                None => {
                    return Err(BdpError::RevisionMismatch {
                        id: target.clone(),
                        expected: want.clone(),
                        found: None,
                    })
                }
            }
        }
        if let Some(pre @ Filter(conds)) = &guards.precondition {
            // ONE GRAMMAR, ONE VALIDATION — and this site did not have it. #468: *"The same grammar
            // and roots govern `list`'s `where`, `export`'s `where`, and a write's
            // `precondition`."* `list` and `export` validated; the write guard went straight to SQL
            // lowering, so a precondition naming a non-member root produced whatever the generated
            // SQL did instead of the ruled 400. Three entry points, and a rule added to two of them
            // is a rule the third quietly disagrees with.
            pre.validate_roots()?;
            if head_rev.is_none() {
                return Err(BdpError::PreconditionFailed {
                    id: target.clone(),
                    detail: "precondition: no current resource to test".into(),
                });
            }
            // $1 = scope, $2 = id; the conditions append $3.. through list's own lowering.
            let mut params: Vec<String> = vec![scope.to_string(), id_s.to_string()];
            let mut where_sql = String::new();
            for cond in conds {
                where_sql.push_str(" and ");
                where_sql.push_str(&list_condition_sql(cond, &mut params)?);
            }
            let sql = format!(
                // `*` for the same reason `list` uses it, and this projection was narrower still:
                // it omitted `type_scope`/`type_id` as well, so a precondition addressing the
                // `authority` root has been failing with a bare `column does not exist` since the
                // 0.2.3 pass made that root addressable. The pass widened `list`'s projection and
                // not this one — the same omission at the second of the three sites, found only
                // because #468 forced a reading of all three.
                "with current as ( \
                    select distinct on (id) * \
                    from resources where scope = $1 and id = $2 order by id, ordinal desc \
                 ) select 1 from current where true{where_sql}"
            );
            let refs: Vec<&(dyn tokio_postgres::types::ToSql + Sync)> =
                params.iter().map(|s| s as &(dyn tokio_postgres::types::ToSql + Sync)).collect();
            if self.client.query_opt(&sql, &refs).await.map_err(be)?.is_none() {
                return Err(BdpError::PreconditionFailed {
                    id: target.clone(),
                    detail: "precondition: filter not satisfied by the current resource".into(),
                });
            }
        }
        Ok(())
    }

    async fn apply_one(&mut self, w: &Write, txn: &str, mode: EdgeMode) -> Result<ResourceId, BdpError> {
        self.apply_with_source(w, txn, mode, None).await
    }

    async fn apply_with_source(&mut self, w: &Write, txn: &str, mode: EdgeMode, source: Option<&restore::CurrentRow>) -> Result<ResourceId, BdpError> {
        self.apply_record(w, txn, mode, source, None).await
    }

    async fn apply_record(&mut self, w: &Write, txn: &str, mode: EdgeMode, source: Option<&restore::CurrentRow>, evidence: Option<&history::WriterEvidence>) -> Result<ResourceId, BdpError> {
        let facts = |op: &str, prev: Option<&str>| match evidence {
            Some(e) => e.encode(op, prev),
            None => prov_json(op, prev),
        };
        w.validate()?;
        match w {
            Write::Create { requested, body } => {
                let scope = self.scope_name.clone();
                // THE ARM DECIDES THE SPELLING; the `head` check below covers all three cases.
                // A minted leaf is a uuid under the prefix, so it cannot collide — but it is
                // checked anyway, because "cannot" is reasoning and the check is one query this
                // path already makes.
                let id_s = match requested {
                    None => Uuid::new_v4().to_string(),
                    Some(r) => match (r.exact(), r.base()) {
                        (Some(exact), _) => exact.0.to_string(),
                        (None, Some(base)) => {
                            RequestedId::under(base, &Uuid::new_v4().to_string()).0.to_string()
                        }
                        (None, None) => unreachable!("RequestedId has exactly two arms"),
                    },
                };
                // `head` returns a TOMBSTONE row too, so this also covers an id that was used and
                // retired — 0.2.3 deletion is terminal and a retired id is never reused.
                if self.head(&scope, &id_s).await?.is_some() {
                    return Err(BdpError::IdentityTaken(ResourceId::head(
                        Scope::Named(ScopeName(scope.clone().into())),
                        Id(id_s.clone().into()),
                    )));
                }
                let rev = Uuid::new_v4().to_string();
                let (ts, ti) = authority_parts(body.authority.as_ref());
                let prov = facts("create", None);
                let (props, meta) = (json_str(&body.body), metadata_str(body.metadata.as_ref()));
                self.insert(&scope, &id_s, &rev, body.r#type.0.as_ref(), ts.as_deref(), ti.as_deref(),
                    Some(&props), Some(&meta), "create", &prov, None, txn, None).await?;
                let edges = derive_edges(mode, &scope, &id_s, body.r#type.0.as_ref(), &body.body);
                self.replace_edges(&scope, &id_s, &rev, edges).await?;
                Ok(ResourceId::pinned(Scope::Named(ScopeName(scope.into())), Id(id_s.into()), Rev(rev.into())))
            }
            Write::Put { target, body, guards } => {
                let scope = self.scope_str(&target.scope);
                let id_s = target.id.0.to_string();
                let head = self.head(&scope, &id_s).await?;
                // THE 409/410 SPLIT ON `put` — the GUARD discriminates, not the operation.
                // Every `put` is id-rooted (`PUT /{id}`), so rooting cannot tell these apart; what
                // does is whether the caller asserted the id was free. Under `ifAbsent` the put
                // CLAIMS the name, so a spent id — live or retired — is `IdentityTaken` (409), the
                // same code as a `create` collision. A BARE put TARGETS the resource, so a retired
                // target is `Erased` (410) unless it carries `revive`. The guard is tested FIRST,
                // because under `ifAbsent` a tombstone is a taken name rather than a gone resource.
                if guards.if_absent {
                    if head.is_some() {
                        return Err(BdpError::IdentityTaken(target.clone()));
                    }
                } else if let Some(h) = &head {
                    if h.op == "delete" && !guards.revive {
                        return Err(BdpError::Erased {
                            id: target.clone(),
                            at: Rev(h.rev.clone().into()),
                        });
                    }
                }
                self.check_guards(&scope, &id_s, target, head.as_ref().filter(|h| !guards.if_present || h.op != "delete").map(|h| h.rev.as_str()), guards).await?;
                let (ts, ti) = authority_parts(body.authority.as_ref());
                let (props, meta) = (json_str(&body.body), metadata_str(body.metadata.as_ref()));
                if let Some(h) = head.as_ref().filter(|h| h.op != "delete") {
                    let authority = (ts.as_deref(), ti.as_deref());
                    if self.state_unchanged(&scope, &id_s, body.r#type.0.as_ref(), authority, &props, &meta).await? {
                        let rev = Rev(h.rev.clone().into());
                        return Ok(ResourceId::pinned(target.scope.clone(), target.id.clone(), rev));
                    }
                }
                let (op, prev, created_at) = match &head {
                    None => ("create", None, source.and_then(|s| s.created_at.as_ref()).map(|t| t.0.to_string())),
                    Some(h) => {
                        let op = if h.op == "delete" { "revive" } else { "update" };
                        (op, Some(h.rev.clone()), Some(h.created_at.clone()))
                    }
                };
                let rev = Uuid::new_v4().to_string();
                let prov = match source {
                    Some(row) => row.provenance(prev.as_deref())?,
                    None => facts(op, prev.as_deref()),
                };
                self.insert(&scope, &id_s, &rev, body.r#type.0.as_ref(), ts.as_deref(), ti.as_deref(),
                    Some(&props), Some(&meta), op, &prov, prev.as_deref(), txn, created_at.as_deref()).await?;
                let edges = derive_edges(mode, &scope, &id_s, body.r#type.0.as_ref(), &body.body);
                self.replace_edges(&scope, &id_s, &rev, edges).await?;
                Ok(ResourceId::pinned(target.scope.clone(), target.id.clone(), Rev(rev.into())))
            }
            Write::Delete { target, guards } => {
                let scope = self.scope_str(&target.scope);
                let id_s = target.id.0.to_string();
                let head = self.head(&scope, &id_s).await?;
                self.check_guards(&scope, &id_s, target, head.as_ref().filter(|h| !guards.if_present || h.op != "delete").map(|h| h.rev.as_str()), guards).await?;

                // A NO-CHANGE DELETE MINTS NOTHING — no revision, no tombstone, no change event.
                // Appendix E.9: a durable change record per resource per commit, "none for a failed
                // or no-change request". Two deletes are no-change:
                //
                //   (a) the id never existed. Minting a tombstone retires an identity that was never
                //       admitted — and under `idModel: permanent` that burns the id FOREVER, so any
                //       caller could permanently consume any unused id just by deleting it. It also
                //       made a later read answer 410 `resource-erased` for something that never
                //       existed, where 404 `resource-not-found` is the truthful answer.
                //   (b) the resource is ALREADY retired. A second tombstone is a second revision and
                //       a second Deleted event for one logical change — the same E.9 breach.
                //
                // Found against the suite's older copy and verified live on this branch in
                // BOTH this backend and inmem; bdp-fs was already correct. Same family as the
                // resurrection vestige.
                //
                // (a) WAS open — faulting `404` against a quiet no-op — and was routed rather than
                // guessed. The ruling landed on the fault, and the merged text settles it: "Deleting
                // an id that NEVER existed is a different case and faults `404`". The arm below is the
                // ruling, not the no-op this comment used to describe.
                match &head {
                    // NOW FAULTS 404 (by ruling): `delete` of an id that never existed is `NotFound`, and
                    // still mints nothing. The quiet no-op was one reading of "idempotent" and the ruling
                    // went against it — an absent target is not a resource to retire, so there is nothing for
                    // `delete` to act on, and the declared 404 has no other natural producer. Reachable here
                    // because this scope retains a retirement record and so CAN tell never-existed from
                    // already-retired; a scope that retains neither (unversioned + reusable) cannot, and
                    // answers the idempotent success instead.
                    None => return Err(BdpError::NotFound(target.clone())),
                    Some(h) if h.op == "delete" => {
                        // Already a tombstone: report the revision it is retired AT, truthfully,
                        // without minting a new one. Idempotent — a retry gets the same answer.
                        return Ok(ResourceId::pinned(
                            target.scope.clone(),
                            target.id.clone(),
                            Rev(h.rev.clone().into()),
                        ));
                    }
                    Some(_) => {}
                }

                let rev = Uuid::new_v4().to_string();
                let prev = head.as_ref().map(|h| h.rev.clone());
                let kind = head.as_ref().map(|h| h.kind.clone()).unwrap_or_default();
                let created_at = head.as_ref().map(|h| h.created_at.clone());
                let prov = facts("delete", prev.as_deref());
                self.insert(&scope, &id_s, &rev, &kind, None, None, None, None, "delete", &prov,
                    prev.as_deref(), txn, created_at.as_deref()).await?;
                // Retirement drops three things at once:
                //   1. this resource's own §80 ref-property rows (its refs are gone);
                //   2. its row, if it IS a relationship (`edge_id`);
                //   3. every relationship bound to it as a STRUCTURAL endpoint — core.lumen §rel
                //      cascades an endpoint's retirement to the relationship, because "a
                //      relationship never outlives a structural endpoint". That is why `to_id`
                //      is included here and not just `from_id`.
                // A SOFT reference is deliberately NOT cascaded: it tolerates a retired target and
                // resolves to the tombstone.
                self.client
                    .execute(
                        "delete from edges where scope=$1 and ( \
                            edge_id = $2 \
                            or (edge_id is null and from_id = $2) \
                            or (edge_id is not null and (from_id = $2 or to_id = $2)) \
                         )",
                        &[&scope, &id_s],
                    )
                    .await
                    .map_err(be)?;
                Ok(ResourceId::pinned(target.scope.clone(), target.id.clone(), Rev(rev.into())))
            }
            Write::Patch { target, patch, guards } => {
                let scope = self.scope_str(&target.scope);
                let id_s = target.id.0.to_string();
                // Read the current head in-transaction (its full state, not just head()'s summary).
                let row = self.client
                    .query_opt(
                        "select rev, op, kind, type_scope, type_id, properties::text, metadata::text, created_at::text \
                         from resources where scope=$1 and id=$2 order by ordinal desc limit 1",
                        &[&scope, &id_s],
                    )
                    .await
                    .map_err(be)?
                    .ok_or_else(|| BdpError::NotFound(target.clone()))?;
                let cur_rev: String = row.get(0);
                let op0: String = row.get(1);
                if op0 == "delete" {
                    return Err(BdpError::Erased { id: target.clone(), at: Rev(cur_rev.into()) });
                }
                self.check_guards(&scope, &id_s, target, Some(cur_rev.as_str()), guards).await?;
                let kind: String = row.get(2);
                let type_scope: Option<String> = row.get(3);
                let type_id: Option<String> = row.get(4);
                let cur_props: String = row.get(5);
                let cur_meta: String = row.get(6);
                let created_at: String = row.get(7);

                // 0.2.3 ROOT-ADDRESSED patch: the delta applies over the representation, so the
                // patchable roots are /body, /metadata, /type and /authority. (Pre-0.2.3 the doc was
                // {properties, metadata} and type/authority were unreachable.) The immutable
                // envelope — id, createdAt, provenance — is read-only and is not in the doc. Same
                // shared applier the other backends use, so patch semantics can't diverge.
                let body_v: serde_json::Value = serde_json::from_str(&cur_props)
                    .map_err(|e| BdpError::Unprocessable(format!("patch: current body not json: {e}")))?;
                let meta_v: serde_json::Value = serde_json::from_str(&cur_meta)
                    .map_err(|e| BdpError::Unprocessable(format!("patch: current metadata not json: {e}")))?;
                let auth_v = match (&type_scope, &type_id) {
                    (s, Some(tid)) if !tid.is_empty() => serde_json::json!({ "scope": s, "id": tid }),
                    _ => serde_json::Value::Null,
                };
                let mut doc = serde_json::json!({
                    "body": body_v,
                    "metadata": meta_v,
                    "type": kind.clone(),
                    "authority": auth_v,
                });
                let patch_v: serde_json::Value = serde_json::from_slice(patch.0.0.as_ref())
                    .map_err(|e| BdpError::Unprocessable(format!("patch: patch document not json: {e}")))?;
                bdp_jsonpatch::apply_representation_patch(&mut doc, &patch_v).map_err(BdpError::Unprocessable)?;
                let body_s = serde_json::to_string(doc.get("body").unwrap_or(&serde_json::Value::Null))
                    .map_err(|e| BdpError::Unprocessable(e.to_string()))?;
                let meta_s = serde_json::to_string(doc.get("metadata").unwrap_or(&serde_json::Value::Null))
                    .map_err(|e| BdpError::Unprocessable(e.to_string()))?;
                // /type and /authority are mutable through patch — the ONLY way they move now.
                let type_s = doc.get("type").and_then(|v| v.as_str()).unwrap_or(kind.as_str()).to_string();
                let (ts2, ti2) = match doc.get("authority") {
                    Some(serde_json::Value::Object(o)) => (
                        o.get("scope").and_then(|v| v.as_str()).map(str::to_string),
                        o.get("id").and_then(|v| v.as_str()).map(str::to_string),
                    ),
                    _ => (None, None),
                };

                let authority = (ts2.as_deref(), ti2.as_deref());
                if self.state_unchanged(&scope, &id_s, &type_s, authority, &body_s, &meta_s).await? {
                    return Ok(ResourceId::pinned(target.scope.clone(), target.id.clone(), Rev(cur_rev.into())));
                }

                let rev = Uuid::new_v4().to_string();
                let prov = facts("update", Some(&cur_rev));
                self.insert(&scope, &id_s, &rev, &type_s, ts2.as_deref(), ti2.as_deref(),
                    Some(&body_s), Some(&meta_s), "update", &prov, Some(&cur_rev), txn, Some(&created_at)).await?;
                let edges = derive_edges(mode, &scope, &id_s, &type_s, &RawJson(Bytes::from(body_s.into_bytes())));
                self.replace_edges(&scope, &id_s, &rev, edges).await?;
                Ok(ResourceId::pinned(target.scope.clone(), target.id.clone(), Rev(rev.into())))
            }
        }
    }
}

/// `authority?` → the stored (type_scope, type_id) pair. Absent ⇒ ad-hoc / duck-typed.
fn authority_parts(a: Option<&ResourceId>) -> (Option<String>, Option<String>) {
    match a {
        Some(r) => ref_parts(r),
        None => (None, None),
    }
}

/// `metadata?` → the stored string. Absent ⇒ `{}` (no metadata).
fn metadata_str(m: Option<&RawJson>) -> String {
    m.map(json_str).unwrap_or_else(|| "{}".to_string())
}

fn ref_parts(r: &ResourceId) -> (Option<String>, Option<String>) {
    let s = match &r.scope {
        Scope::This => None,
        Scope::Web => Some("WEB".to_string()),
        Scope::Named(n) => Some(n.0.to_string()),
    };
    (s, Some(r.id.0.to_string()))
}

fn scope_from_opt(s: Option<String>) -> Scope {
    match s.as_deref() {
        None => Scope::This,
        Some("WEB") => Scope::Web,
        Some(n) => Scope::Named(ScopeName(n.into())),
    }
}

/// A non-delete `resources` row → the unified `Resource` (v0.2.2). Shared by `get` (one row) and
/// `export` (every revision). Column order: rev, op, kind, type_scope, type_id, properties, metadata,
/// created_at, committed_at, prev_rev. `type_id`→`authority` (absent ⇒ ad-hoc), `properties`→`body`;
/// a postgres scope is `Durable`. Callers handle the op=="delete" tombstone case themselves.
/// The envelope columns, IN THE ORDER [`resource_from_row`] READS THEM (positions 0..=9).
///
/// One spelling, because it was four: `get`, `revisions`, `export` and now `list` each wrote this
/// list out, and `resource_from_row` reads it POSITIONALLY — so a column added to one spelling and
/// not the others does not fail to compile and does not fail loudly. It mis-reads, with `rev`
/// taking an id's value and every field after it shifted by one. A caller appending its own column
/// (`revisions` needs `ordinal`, `list` needs `id`) appends it AFTER these, never before.
const ENVELOPE_COLS: &str = "rev, op, kind, type_scope, type_id, properties::text, \
                             metadata::text, created_at::text, committed_at::text, prev_rev, provenance->>'inception' as inception";

fn resource_from_row(scope: &Scope, id: &Id, row: &tokio_postgres::Row) -> Resource {
    let rev: String = row.get(0);
    let op: String = row.get(1);
    let kind: String = row.get(2);
    let type_scope: Option<String> = row.get(3);
    let type_id: Option<String> = row.get(4);
    // OPTION, not String: a delete row stores NULL properties, and `row.get::<_, String>` PANICS
    // on NULL rather than erroring. Before rc2 no tombstone ever reached this function — `get`
    // refused them and `revisions` filtered them out in SQL — so a non-null column was a safe
    // assumption exactly as long as tombstones were unreachable. Making them reachable is what
    // exposed it, and it surfaced as a panic in a test rather than a wrong answer.
    let properties: Option<String> = row.get(5);
    let metadata: Option<String> = row.get(6);
    let created_at: String = row.get(7);
    let committed_at: String = row.get(8);
    let prev: Option<String> = row.get(9);
    let authority = type_id
        .filter(|t| !t.is_empty())
        .map(|tid| ResourceId { scope: scope_from_opt(type_scope), id: Id(tid.into()), rev: None });
    Resource {
        id: ResourceId::pinned(scope.clone(), id.clone(), Rev(rev.into())),
        authority,
        r#type: Kind(kind.into()),
        // A tombstone's body is `null` (rc2 `rep`), mirroring inmem.
        body: if op == "delete" {
            RawJson(Bytes::from_static(b"null"))
        } else {
            RawJson(Bytes::from(properties.unwrap_or_default().into_bytes()))
        },
        // Only id/type/body are always present (0.2.3) — absent metadata stays absent rather than
        // becoming an empty object.
        metadata: metadata
            .filter(|m| !m.is_empty() && m != "{}")
            .map(|m| RawJson(Bytes::from(m.into_bytes()))),
        provenance: Some(Provenance {
            principals: vec![],
            inception: inception_of(row.get("inception")),
            committed_at: Timestamp(rfc3339(committed_at.as_str()).into()),
            message: None,
            previous_revision: prev.map(|p| Rev(p.into())),
        }),
        created_at: Some(Timestamp(rfc3339(created_at.as_str()).into())),
        storage_class: Some(StorageClass::Durable),
        // Derived from the row's op, like inmem — the log is the single source.
        retired: (op == "delete").then_some(true),
    }
}

fn json_str(r: &RawJson) -> String {
    if r.0.is_empty() {
        "{}".to_string()
    } else {
        String::from_utf8_lossy(&r.0).to_string()
    }
}

/// Postgres renders a `timestamptz` as `2026-11-23 17:17:01.352115+00` — ISO-ish, but not RFC 3339:
/// a space where the date-time separator should be `T`, and a bare `+00` offset. `Timestamp` is
/// specified as RFC 3339, and this is the boundary where a stored value becomes one, so it is
/// normalized here rather than at each of the five construction sites.
///
/// Found by driving the CLI against pg and reading what came out — the kind of thing no round-trip
/// test catches, because a value that is wrong in the same way going both directions still matches
/// itself.
fn rfc3339(ts: &str) -> String {
    let t = ts.trim();
    if t.is_empty() {
        return String::new();
    }
    // Already RFC 3339 (or something this function should not second-guess).
    if t.contains('T') {
        return t.to_string();
    }
    let t = t.replacen(' ', "T", 1);
    // `+00` / `-05` need the minutes RFC 3339 requires; a bare UTC offset is better spelled `Z`.
    if let Some(pos) = t.rfind(['+', '-']).filter(|&p| p > 10) {
        let (stamp, offset) = t.split_at(pos);
        return match offset {
            "+00" | "+0000" | "+00:00" => format!("{stamp}Z"),
            o if o.len() == 3 => format!("{stamp}{o}:00"),
            o => format!("{stamp}{o}"),
        };
    }
    // No offset at all: the column is UTC, so say so explicitly rather than leaving it floating.
    format!("{t}Z")
}

/// A `FieldPath` -> (a jsonb SQL EXPRESSION, postgres text-array path literal). ROOT-ADDRESSED
/// (0.2.3): the first segment names the envelope member and the rest is the jsonb path for
/// `#>>`/`#>`.
///
/// It returns an expression rather than a column name because only TWO of the nine roots are jsonb
/// columns (#468 made the filterable roots the whole closed envelope). `type` is the scalar `kind`
/// column, `authority` the stored `(type_scope, type_id)` pair, `id` the `(id, rev)` pair,
/// `createdAt` a `timestamptz`, `provenance` is built from three columns, `storageClass` is a
/// constant and `retired` is computed from `op` — none can be a jsonb column reference, so each is
/// lifted into jsonb here. ONE mechanism for every root, which leaves `#>`/`#>>` working for the
/// `has`/`missing` arms as much as for `compare`.
///
/// The widening has happened twice now, and the second time was the same miss as the first: before
/// the 0.2.3 pass `["type"]` and `["authority","id"]` matched NOTHING on this backend while fs
/// matched both correctly, and no case noticed, because every list case in the suite addressed
/// `["body", ..]`. Five more roots arrived with #468 and the suite still only addressed `["body",
/// ..]` plus the two that pass had added. A root nothing exercises is a root nobody knows is
/// broken, which is why the grid case that came with this change walks all nine by name.
///
/// The `body` member lives in the `properties` COLUMN: that spelling is pre-0.2.3 and stays, because
/// it is internal and mapped at the trait boundary. The filter grammar's root was the last place the
/// old spelling was externally visible — the 0.2.2 pass renamed the trait field but not this.

/// The SQL that renders a `timestamptz` column exactly as the READ path renders it.
///
/// `resource_from_row` reads `created_at::text` / `committed_at::text` and pushes it through
/// `rfc3339`, which replaces the date-time space with `T` and spells a `+00` offset as `Z`. A
/// filter that compared against postgres's own json rendering instead (`to_jsonb(created_at)` →
/// `…+00:00`) would disagree with the string a client just read back from a `get` — same instant,
/// different text, and `compare` on a timestamp is LEXICAL in v0, so it would simply never match.
///
/// Starting from `::text` is what makes this exact rather than approximately right: the read path
/// starts from the same `::text` on the same connection, so the session TimeZone and postgres's own
/// trailing-zero behaviour in the microseconds field are shared rather than re-derived. Mirroring
/// `rfc3339`'s transformation of a string is reliable; reconstructing its OUTPUT with `to_char`
/// would need `.US` to guess how many fractional digits postgres chose to print.
fn rfc3339_sql(col: &str) -> String {
    format!(
        "(case when right({col}::text, 3) = '+00' \
           then replace(left({col}::text, length({col}::text) - 3), ' ', 'T') || 'Z' \
           when {col}::text ~ '[+-][0-9]{{2}}$' then replace({col}::text, ' ', 'T') || ':00' \
           else replace({col}::text, ' ', 'T') end)"
    )
}

/// The `authority` member as stored: `{scope?, id}`, or SQL NULL for an ad-hoc resource.
const AUTHORITY: &str = "(case when type_id is null or type_id = '' then null::jsonb \
     when type_scope is null then jsonb_build_object('id', type_id) \
     else jsonb_build_object('scope', type_scope, 'id', type_id) end)";

/// [`AUTHORITY`] as the scope whose URL is parameter `$base` serves it: the SQL of
/// [`bdp_primitives::served_scope`].
fn served_authority_sql(base: usize) -> String {
    format!(
        "(case when type_id is null or type_id = '' then null::jsonb else jsonb_build_object(\
         'scope', (case when type_scope in ('WEB', 'uri') then 'uri' \
                        when type_scope ~ '^[A-Za-z][A-Za-z0-9+.-]*:' then type_scope \
                        else ${base}::text end), \
         'id', type_id) end)"
    )
}

fn pg_path(field: &FieldPath) -> (String, String) {
    let segs = &field.0;
    // `scope` is omitted when absent so the object matches what fs exposes; `jsonb_build_object`
    // would otherwise carry an explicit `"scope": null`.
    // THE NINE ROOTS, in envelope order (gastownhall/bdp#468, 2026-11-28): the filterable
    // roots are EXACTLY the closed `rep<T>` envelope. Only `body` and `metadata` are jsonb columns;
    // the other seven are scalar columns, a derived pair, or computed from `op`, so each is lifted
    // into jsonb here — ONE mechanism for every root, which keeps `#>`/`#>>` working for the
    // `has`/`missing` arms as much as for `compare`.
    //
    // Every arm mirrors `resource_from_row` member for member, because that is the document a
    // client actually saw: it filters on what a `get` returned, so the filter's view of a member
    // and the read's view have to be one document or the filter answers about something else.
    let id_obj = "jsonb_build_object('id', id, 'rev', rev)";
    let created = rfc3339_sql("created_at");
    let committed = rfc3339_sql("committed_at");
    // `jsonb_strip_nulls` is how a key is OMITTED rather than set to null: `previousRevision` is
    // absent on a first revision, and `message` is never stored by this backend — matching
    // `resource_from_row`, which leaves both `None`.
    let provenance = format!(
        "jsonb_strip_nulls(jsonb_build_object('principals', '[]'::jsonb, 'inception', \
         (provenance->>'inception'), 'committedAt', {committed}, \
         'previousRevision', prev_rev))"
    );
    let (expr, rest): (String, &[String]) = match segs.first().map(String::as_str) {
        // `{id, rev}`, NOT a bare id string: a pg read returns a PINNED id, so `rev` is present
        // here and absent on fs (which is `Unversioned`). `scope` is omitted on both — a read of a
        // resource in the operating scope emits no `scope`.
        Some("id") => (id_obj.to_string(), &segs[1..]),
        Some("authority") => (AUTHORITY.to_string(), &segs[1..]),
        Some("type") => ("to_jsonb(kind)".to_string(), &segs[1..]),
        // A tombstone's body is JSON `null`, so any member under it is absent. Only a write's
        // precondition ever tests a tombstone.
        Some("body") => (
            "(case when op = 'delete' then 'null'::jsonb else properties end)".to_string(),
            &segs[1..],
        ),
        Some("metadata") => ("metadata".to_string(), &segs[1..]),
        Some("provenance") => (provenance, &segs[1..]),
        Some("createdAt") => (format!("to_jsonb({created})"), &segs[1..]),
        Some("storageClass") => ("'\"durable\"'::jsonb".to_string(), &segs[1..]),
        // SQL NULL (absent) on a live revision rather than `false`, matching `retired?: bool` on
        // the wire: `missing ["retired"]` selects the live resources.
        Some("retired") => (
            "(case when op = 'delete' then 'true'::jsonb else null::jsonb end)".to_string(),
            &segs[1..],
        ),
        // UNREACHABLE: every entry point calls `Filter::validate_roots` first, which faults 400 on
        // a non-member first segment. It resolves to json `null` — a no-match — rather than falling
        // back to the body, which #468 forbids outright, and asserts in debug so a caller that
        // skipped validation fails loudly in tests instead of answering about the wrong member.
        _ => {
            debug_assert!(
                false,
                "pg_path reached a non-member root {:?}; the caller skipped validate_roots",
                segs.first()
            );
            ("null::jsonb".to_string(), &segs[..])
        }
    };
    // cleanroom: path segments are structural identifiers from a trusted filter DU; a production
    // impl would pass the path as a `$n::text[]` param rather than interpolate.
    (expr, format!("{{{}}}", rest.join(",")))
}

/// A JSON value -> the text form `#>>` returns (a string field yields the unquoted string).
fn json_scalar_text(v: &RawJson) -> String {
    match serde_json::from_slice::<serde_json::Value>(&v.0) {
        Ok(serde_json::Value::String(s)) => s,
        Ok(serde_json::Value::Null) => String::new(),
        Ok(other) => other.to_string(),
        Err(_) => String::from_utf8_lossy(&v.0).to_string(),
    }
}

/// Lower one `ListCondition` to a SQL predicate, appending its value params (positional $n).
fn list_condition_sql(cond: &ListCondition, params: &mut Vec<String>) -> Result<String, BdpError> {
    let mut push = |v: String| -> usize {
        params.push(v);
        params.len()
    };
    Ok(match cond {
        ListCondition::Compare { field, op, value } => {
            let (col, path) = pg_path(field);
            let operand: serde_json::Value =
                serde_json::from_slice(&value.0).map_err(|e| BdpError::InvalidParameter {
                    param: "where".into(),
                    detail: format!("the comparison value is not JSON: {e}"),
                })?;
            let sqlop = match op {
                // By JSON value, which is what jsonb equality is: `1` is not `"1"`, and `1` is
                // `1.0`. An absent member is SQL NULL, so none of the three matches it.
                CompareOp::Eq | CompareOp::Ne | CompareOp::In => {
                    if *op == CompareOp::In && !operand.is_array() {
                        return Ok("false".to_string());
                    }
                    let n = push(String::from_utf8_lossy(&value.0).into_owned());
                    let found = format!("({col} #> '{path}')");
                    return Ok(match op {
                        CompareOp::Eq => format!("{found} = ${n}::text::jsonb"),
                        CompareOp::Ne => format!("{found} <> ${n}::text::jsonb"),
                        _ => format!("{found} in (select jsonb_array_elements(${n}::text::jsonb))"),
                    });
                }
                CompareOp::Lt => "<",
                CompareOp::Le => "<=",
                CompareOp::Gt => ">",
                CompareOp::Ge => ">=",
            };
            // An ordering operator matches only a value of the operand's JSON type (bdp#766).
            // `case` keeps the cast from running on any other type; `collate "C"` is code point
            // order.
            let (kind, lhs, cast) = match &operand {
                serde_json::Value::Number(_) => {
                    ("number", format!("({col} #>> '{path}')::numeric"), "::text::numeric")
                }
                serde_json::Value::String(_) => {
                    ("string", format!("({col} #>> '{path}') collate \"C\""), "")
                }
                serde_json::Value::Bool(_) => {
                    ("boolean", format!("({col} #>> '{path}')::boolean"), "::text::boolean")
                }
                _ => return Ok("false".to_string()),
            };
            let n = push(json_scalar_text(value));
            format!(
                "case when jsonb_typeof({col} #> '{path}') = '{kind}' \
                 then {lhs} {sqlop} ${n}{cast} else false end"
            )
        }
        ListCondition::Matches { field, pattern, using } => {
            let (col, path) = pg_path(field);
            match using {
                MatchKind::Substring => {
                    let n = push(format!("%{pattern}%"));
                    format!("({col} #>> '{path}') ilike ${n}")
                }
                MatchKind::Regex => {
                    let n = push(pattern.clone());
                    format!("({col} #>> '{path}') ~ ${n}")
                }
                MatchKind::Glob => return Err(BdpError::Unprocessable("list: glob match not wired".into())),
            }
        }
        // `#>` is SQL NULL only for an absent member, so one holding `null` or `""` is present.
        ListCondition::Has { field } => {
            let (col, path) = pg_path(field);
            format!("({col} #> '{path}') is not null")
        }
        ListCondition::Missing { field } => {
            let (col, path) = pg_path(field);
            format!("({col} #> '{path}') is null")
        }
        // An absent member makes the inner SQL NULL, which is a no-match, so `not` must match it.
        ListCondition::Not { condition } => {
            format!("not coalesce(({}), false)", list_condition_sql(condition, params)?)
        }
        ListCondition::ServedFrom { base, condition } => {
            let n = push(base.clone());
            list_condition_sql(condition, params)?.replace(AUTHORITY, &served_authority_sql(n))
        }
        ListCondition::IsType { r#type, r#match } => {
            let t = r#type.r#type.0.clone();
            let by_path = match r#match {
                TypeMatch::Exact => {
                    let n = push(t);
                    format!("kind = ${n}")
                }
                TypeMatch::IsA => {
                    // The type itself or any descendant `type/...`: an indexed range scan via
                    // resources_kind (text_pattern_ops).
                    let n = push(t.clone());
                    let m = push(format!("{t}/%"));
                    let by_path = format!("(kind = ${n} or kind like ${m})");
                    if ad_hoc_can_be_a(&t) {
                        by_path
                    } else {
                        format!("({by_path} and coalesce(type_id, '') <> '')")
                    }
                }
            };
            match &r#type.authority {
                None => by_path,
                Some(want) => {
                    let (scope, id) = ref_parts(want);
                    let n = push(id.unwrap_or_default());
                    let scope = match scope {
                        Some(scope) => {
                            let m = push(scope);
                            format!("type_scope = ${m}")
                        }
                        None => "type_scope is null".to_string(),
                    };
                    format!("({by_path} and type_id = ${n} and {scope})")
                }
            }
        }
        // An advertised `list` op given a condition KIND beyond its advertised set
        // (pg advertises Compare/Matches/Has/Missing/IsType) is refused, not answered as a
        // generic payload error and not not_implemented.
        // IN VOCABULARY AND UNSUPPORTED, which is the ruled class and NOT what this comment
        // used to say. It read "Outside the advertised vocabulary", and #466 reframes D.8's
        // 400 block on exactly that word: OUT-of-vocabulary is `malformed-request` (an input
        // the operation does not have, like `If-None-Match` on `patch`), while an IN-vocabulary
        // option the scope cannot honour is `invalid-parameter`. `ListCaps.conditions`
        // advertises the kind set, so a kind outside it is an advertised-false option and
        // squarely in vocabulary. The answer never moved; the words for it did, and they were
        // the other code's. MERGED: PR #466 at `bf3b6b67`, now on spec main -- so this cites the
            // normative text and no longer a relay of a held PR.
        //
        // Not past a bound either, so not 422 (ea2495c6 +
        // ae703386, PR #460). `ListCaps.conditions` is the SCOPE-WIDE Filter advertisement, not the op
        // called — the rationale and the three spec anchors are in bdp-inmem's `matches_condition`.
        other => return Err(BdpError::InvalidParameter {
            param: "where".into(),
            detail: format!(
                "condition kind not in the advertised set: {other:?}. `ListCaps.conditions` is \
                 the Filter vocabulary for the whole scope, which `export` and the write-guard \
                 `precondition` defer to, so this is not a claim that `list` was the operation \
                 called. Omit the condition."
            ),
        }),
    })
}

/// The stored `op` → `provenance.inception`.
fn inception_of(op: &str) -> Inception {
    match op {
        "create" => Inception::Create,
        "revive" => Inception::Revive,
        "import" => Inception::Import,
        _ => Inception::Unknown,
    }
}

fn prov_json(inception: &str, prev: Option<&str>) -> String {
    serde_json::json!({ "principals": [], "inception": inception, "previousRevision": prev }).to_string()
}

/// A derived edge — the runtime form of one `edges` row (scope/from/rev filled at insert time).
/// The reserved `fromprop` marker on an adjacency row that came from a RELATIONSHIP RESOURCE rather
/// than from a holder's ref-property. A relationship is traversed by `family` (its type), never by
/// a property name, so this value only has to be distinct from any real property path.
const REL_FROMPROP: &str = "@rel";

struct Edge {
    fromprop: String,
    /// The adjacency's tail. `None` ⇒ the holder itself (a §80 ref-property edge). `Some` ⇒ the
    /// relationship's `source`, which is NOT the resource the edge was derived from.
    from_id: Option<String>,
    to_scope: String,
    to_id: String,
    idx: Option<i32>,
    family: String,
    /// The relationship resource's OWN id, when this row was derived from one. `None` for a
    /// holder-ref edge. This is what keys re-derivation and retirement for a relationship, because
    /// its adjacency is `source -> target` and so is not keyed by the resource that owns it.
    edge_id: Option<String>,
}

#[derive(Clone, Copy, PartialEq)]
enum EdgeMode {
    // Native walk callers use the original top-level ref-property convention.
    Native,
    // Installed Core accepts arbitrary JSON. Only the relationship vocabulary
    // recognized by Stdlib graph contributes adjacency in this profile.
    Installed,
}

fn derive_edges(mode: EdgeMode, scope_name: &str, self_id: &str, type_path: &str, props: &RawJson) -> Vec<Edge> {
    let relationship = matches!(type_path, "rel" | "core/rel")
        || type_path.starts_with("rel/") || type_path.starts_with("core/rel/");
    if mode == EdgeMode::Installed && !relationship {
        return Vec::new();
    }
    let v: serde_json::Value = serde_json::from_slice(&props.0).unwrap_or(serde_json::Value::Null);
    let mut out: Vec<Edge> = Vec::new();
    let mut seen: BTreeSet<(String, String)> = BTreeSet::new();
    if let serde_json::Value::Object(map) = &v {
        if let (Some(src), Some(tgt)) = (map.get("source"), map.get("target")) {
            if let (Some(s), Some(t)) = (
                as_ref("source", src, None, scope_name),
                as_ref("target", tgt, None, scope_name),
            ) {
                // The local adjacency index has no source scope. Never
                // collapse an external endpoint onto a same-named local row.
                if s.to_scope != scope_name || t.to_scope != scope_name {
                    return Vec::new();
                }
                return vec![Edge {
                    fromprop: REL_FROMPROP.to_string(),
                    from_id: Some(s.to_id),
                    to_scope: t.to_scope,
                    to_id: t.to_id,
                    idx: None,
                    // The relationship TYPE is the traversal family, so a walk can scope to one
                    // relationship type without touching another between the same endpoints.
                    family: type_path.to_string(),
                    edge_id: Some(self_id.to_string()),
                }];
            }
        }
    }

    if mode == EdgeMode::Installed {
        return out;
    }
    if let serde_json::Value::Object(map) = v {
        for (k, val) in map {
            match &val {
                serde_json::Value::Object(_) => {
                    if let Some(e) = as_ref(&k, &val, None, scope_name) {
                        if seen.insert((e.fromprop.clone(), e.to_id.clone())) {
                            out.push(e);
                        }
                    }
                }
                serde_json::Value::Array(arr) => {
                    for (i, el) in arr.iter().enumerate() {
                        if let Some(e) = as_ref(&k, el, Some(i as i32), scope_name) {
                            if seen.insert((e.fromprop.clone(), e.to_id.clone())) {
                                out.push(e);
                            }
                        }
                    }
                }
                _ => {}
            }
        }
    }
    out
}

fn as_ref(prop: &str, val: &serde_json::Value, idx: Option<i32>, scope_name: &str) -> Option<Edge> {
    let obj = val.as_object()?;
    let id = obj.get("id")?.as_str()?;
    let to_scope = obj.get("scope").and_then(|s| s.as_str()).unwrap_or(scope_name).to_string();
    Some(Edge {
        fromprop: prop.to_string(),
        from_id: None,
        to_scope,
        to_id: id.to_string(),
        idx,
        family: prop.to_string(),
        edge_id: None,
    })
}

fn scope_from_str(s: &str) -> Scope {
    match s {
        "WEB" => Scope::Web,
        n => Scope::Named(ScopeName(n.into())),
    }
}

fn one(r: ResourceId, transaction: Option<Transaction>) -> BdpResult<ResourceId> {
    let rev = r.rev.clone();
    BdpResult::ok(r).with_protocol(ProtocolMeta { rev, transaction, ..Default::default() })
}

impl BdpScope for PgScope {
    fn types(&self) -> Vec<TypeDecl> {
        if self.common { bdp_common::types(true) } else { vec![] }
    }

    fn operations(&self) -> Vec<OperationDecl> {
        if self.common { bdp_common::operations(true) } else { vec![] }
    }

    async fn call(&self, op: &ResourceId, req: Request) -> Result<BdpResult<CallReply>, BdpError> {
        if !self.common { return Ok(BdpResult::not_implemented()); }
        let mut writer = self.writer.as_ref().unwrap().lock().await;
        let tx = writer.transaction().await.map_err(be)?;
        tx.query_one("select pg_advisory_xact_lock(hashtextextended($1, 623))", &[&self.scope_name]).await.map_err(be)?;
        let mut s = PgScope { traced: self.traced, common: self.common, importing:false, changed:false, client:tx, scope_name:self.scope_name.clone(), writer:None };
        let before = s.common_snapshot().await?;
        let plan = before.plan(op, &req)?;
        let txn = Uuid::new_v4().to_string();
        let mut last = None;
        for write in &plan.writes {
            last = Some(s.apply_one(write, &txn, EdgeMode::Installed).await?);
        }
        let after = if last.is_some() { s.common_snapshot().await? } else { before };
        let result = plan.reply(&after, last.as_ref())?;
        s.client.commit().await.map_err(be)?;
        Ok(result)
    }

    fn capabilities(&self) -> Vec<PrimitiveCapabilities> {
        let mut caps = vec![
            PrimitiveCapabilities::Get(GetCaps { selector: false }),
            PrimitiveCapabilities::Resolve(ResolveCaps { selector: false, max_batch: None }),
            PrimitiveCapabilities::Create(CreateCaps { server_allocates_id: true, client_proposed_id: true, idempotency_key: false }),
            // 0.2.3 guards: all three honored on the ops that carry them. `envelope_spill` is OFF —
            // an over-budget guard faults `RequestTooLarge` rather than spilling to a body.
            PrimitiveCapabilities::Put(PutCaps {
                if_match: true,
                if_none_match: true,
                precondition: true,
                revive: true,
            }),
            PrimitiveCapabilities::Patch(PatchCaps {
                if_match: true,
                precondition: true,
            }),
            PrimitiveCapabilities::Delete(DeleteCaps {
                if_match: true,
                precondition: true,
            }),
            PrimitiveCapabilities::Apply(ApplyCaps { max_writes: None, acyclicity: true }),
            // `selector: false` — no backend here implements a selector on ANY read, so
            // this advertisement follows the fact rather than aspiring to it.
            PrimitiveCapabilities::Export(ExportCaps { revisions: true, selector: false }),
            PrimitiveCapabilities::Import(ImportCaps { history_restore: false, window: None }),
            // `window: None` SAYS one-shot rather than merely being one-shot: this
            // importer is SetCurrent-only and non-resumable, so it advertises no
            // admission window and a caller is told not to expect resume.
            PrimitiveCapabilities::Changes(ChangesCaps { sse: false, jsonl: true, filter: false, selector: false }),
            PrimitiveCapabilities::List(ListCaps {
                conditions: vec![
                    ConditionKind::Compare,
                    ConditionKind::Matches,
                    ConditionKind::Has,
                    ConditionKind::Missing,
                    ConditionKind::IsType,
                    ConditionKind::Not,
                ],
                selector: false,
                sort: false,
                max_limit: None,
            }),
        ];
        // GATED ON THE SCOPE'S OWN REVISION MODEL rather than hardcoded. rc1: `revisions` is
        // "offered only by a `versioned` scope". Reading the trait means the advertisement follows
        // the fact if this backend's revision model ever changes.
        if self.scope_capabilities().revision_model == RevisionModel::Versioned {
            caps.push(PrimitiveCapabilities::Revisions(RevisionsCaps { selector: false }));
        }
        caps
    }

    /// Versioned and PERMANENT: the append-only revision log is the source of truth, so every
    /// change mints a revision and the tombstone is kept — a retired id is never reused. Durable.
    fn scope_capabilities(&self) -> ScopeCapabilities {
        ScopeCapabilities {
            storage_classes: vec![StorageClass::Durable],
            revision_model: RevisionModel::Versioned,
            id_model: IdModel::Permanent,
            aliases: None,
            body_form_spill: false,
        }
    }

    fn supports_core_write(&self) -> bool { true }

    async fn core_write(&self, target: Option<&ResourceId>, preview: bool, allow_missing: bool, guards: &Guards,
        plan: impl FnOnce(Option<&Resource>) -> Result<Write, BdpError> + Send,
    ) -> Result<(ResourceId, Option<Resource>), BdpError> {
        let mut writer = self.writer.as_ref().unwrap().lock().await;
        let tx = writer.transaction().await.map_err(be)?;
        tx.query_one("select pg_advisory_xact_lock(hashtextextended($1, 623))", &[&self.scope_name]).await.map_err(be)?;
        let mut s = PgScope { traced: self.traced, common: self.common, importing:false, changed:false, client:tx, scope_name:self.scope_name.clone(), writer:None };
        let snapshot = if self.common { Some(s.common_snapshot().await?) } else { None };
        let old = if let Some(r) = target {
            match s.head(&s.scope_name, &r.id.0).await? {
                Some(h) if h.op != "delete" => {
                    if let Some(view) = &snapshot {
                        let stored = view.stored_guards(r, guards);
                        s.check_guards(&s.scope_name, &r.id.0, r, Some(&h.rev), &stored).await?;
                        view.check_body(r, guards)?;
                    } else {
                        s.check_guards(&s.scope_name, &r.id.0, r, Some(&h.rev), guards).await?;
                    }
                    Some(s.read_core_revision(&r.id, &h.rev).await?)
                }
                Some(h) if !allow_missing => return Err(BdpError::Erased {id:r.clone(), at:Rev(h.rev.into())}),
                None if !allow_missing => return Err(BdpError::NotFound(r.clone())),
                _ => None,
            }
        } else { None };
        let mut write = plan(old.as_ref())?;
        if let Some(view) = snapshot {
            bdp_common::prepare(&mut write, old.as_ref(), true)?;
            view.validate_core_write(&mut write)?;
        }
        if preview {
            let Write::Delete { target, .. } = write else {
                return Err(BdpError::Backend("expected delete preview".into()));
            };
            s.client.rollback().await.map_err(be)?;
            return Ok((target, None));
        }
        let id = s.apply_one(&write, &Uuid::new_v4().to_string(), EdgeMode::Installed).await?;
        let mut receipt = if matches!(write, Write::Delete { .. }) { None } else {
            Some(s.read_core_revision(&id.id, &id.rev.as_ref().unwrap().0).await?)
        };
        if self.common {
            if let Some(rep) = &mut receipt { s.common_snapshot().await?.decorate(rep); }
        }
        s.client.commit().await.map_err(be)?;
        Ok((id, receipt))
    }

    async fn get(&self, r: &ResourceId, selector: Option<&Selector>) -> Result<BdpResult<Resource>, BdpError> {
        // GOVERN-THE-FLAG (core.lumen:1654, merged): this scope advertises `GetCaps.selector:
        // false`, so a supplied selector is DECLINED 400 rather than silently ignored. It used to
        // bind as `_selector` and return the full representation with a 200 — "MUST NOT silently
        // ignore the parameter and return an unqualified success ... a discovery flag a client
        // cannot rely on to predict the outcome is a conformance defect, not a nicety."
        reject_unsupported_selector(SelectorSite::Get, selector, &self.capabilities())?;
        let scope = self.scope_str(&r.scope);
        let id = r.id.0.to_string();
        let cols = ENVELOPE_COLS;
        let row = match &r.rev {
            Some(rev) => {
                self.client
                    .query_opt(&format!("select {cols} from resources where scope=$1 and id=$2 and rev=$3"), &[&scope, &id, &rev.0.to_string()])
                    .await
                    .map_err(be)?
            }
            None => {
                self.client
                    .query_opt(&format!("select {cols} from resources where scope=$1 and id=$2 order by ordinal desc limit 1"), &[&scope, &id])
                    .await
                    .map_err(be)?
            }
        };
        let row = row.ok_or_else(|| BdpError::NotFound(r.clone()))?;
        let rev: String = row.get(0);
        let op: String = row.get(1);
        // UNPINNED only. rc2 `rep`: "An UNPINNED read of a retired resource faults `410 Gone`; the
        // tombstone is still reachable by pinning its `rev`." Before rc2 both answered `Erased`,
        // so the revision this error NAMES in `at` was one the caller could not then read.
        // Mirrors inmem.
        if op == "delete" && r.rev.is_none() {
            return Err(BdpError::Erased { id: r.clone(), at: Rev(rev.into()) });
        }
        let mut rep = resource_from_row(&r.scope, &r.id, &row);
        if self.common && r.rev.is_none() && scope == self.scope_name {
            self.common_snapshot().await?.decorate(&mut rep);
        }
        Ok(BdpResult::ok(rep).with_protocol(ProtocolMeta { rev: Some(Rev(rev.into())), ..Default::default() }))
    }

    /// resolve — batch read. Each ref maps to Present / Absent (unknown id) / Erased (tombstoned),
    /// reusing `get`'s single-ref semantics so the Present/Absent/Erased decision lives in one place.
    /// (A batched `id = any($1)` query is a later optimization; per-ref is correct and keeps parity
    /// with `get`.)
    async fn resolve(&self, refs: &[ResourceId], selector: Option<&Selector>)
        -> Result<BdpResult<Vec<ResolvedResource>>, BdpError> {
        // REFUSED HERE, BEFORE THE FORWARD TO `get`. `resolve` loops over `get` internally, so
        // letting get's guard catch it would answer a caller who asked about `resolve` with a fault
        // naming `GetCaps.selector` — leaking an implementation detail and sending them to the
        // wrong flag to fix it. Its own site, its own capability field.
        reject_unsupported_selector(SelectorSite::Resolve, selector, &self.capabilities())?;
        let mut out = Vec::with_capacity(refs.len());
        for r in refs {
            let resolved = match self.get(r, selector).await {
                Ok(res) => match res.value {
                    Some(rep) => ResolvedResource::Present(rep),
                    None => ResolvedResource::Absent,
                },
                Err(BdpError::NotFound(_)) => ResolvedResource::Absent,
                Err(BdpError::Erased { at, .. }) => ResolvedResource::Erased(at),
                Err(e) => return Err(e),
            };
            out.push(resolved);
        }
        Ok(BdpResult::ok(out))
    }

    async fn create(&self, requested: Option<RequestedId>, body: CreateBody) -> Result<BdpResult<ResourceId>, BdpError> {
        let (mut rows, transaction) = self.commit(&[Write::Create { requested, body }], false).await?;
        Ok(one(rows.pop().unwrap(), transaction))
    }

    async fn put(&self, target: ResourceId, body: CreateBody, guards: Guards) -> Result<BdpResult<ResourceId>, BdpError> {
        let (mut rows, transaction) = self.commit(&[Write::Put { target, body, guards }], false).await?;
        Ok(one(rows.pop().unwrap(), transaction))
    }

    async fn delete(&self, target: ResourceId, guards: Guards) -> Result<BdpResult<ResourceId>, BdpError> {
        if guards.if_absent {
            return Err(BdpError::Unprocessable("delete: ifAbsent is a put-only guard".into()));
        }
        let (mut rows, transaction) = self.commit(&[Write::Delete { target, guards }], false).await?;
        Ok(one(rows.pop().unwrap(), transaction))
    }

    async fn patch(&self, target: ResourceId, patch: JsonPatch, guards: Guards) -> Result<BdpResult<ResourceId>, BdpError> {
        if guards.if_absent {
            return Err(BdpError::Unprocessable("patch: ifAbsent is a put-only guard".into()));
        }
        let (mut rows, transaction) = self.commit(&[Write::Patch { target, patch, guards }], false).await?;
        Ok(one(rows.pop().unwrap(), transaction))
    }

    /// export — a self-describing stream: Begin(cursor) · Record(Resource)* · End(count).
    /// The cursor is the scope's current max ordinal (the snapshot's consistency point). Covers
    /// revisions — the history of ONE resource, oldest-first (core.lumen#revisions). Mirrors inmem,
    /// including the two decisions worth stating:
    ///
    /// TOMBSTONES ARE INCLUDED as of rc2 (`a61a499e`), reversing what this comment argued. A
    /// tombstone "appears in `revisions` (which yields `Resource`)", carrying `retired: true` and
    /// a `null` body — rc2 added the envelope member that rc1's types lacked. The omission was
    /// right about the type and wrong about the intent. Mirrors inmem; the SQL no longer filters
    /// `op<>'delete'`.
    ///
    /// PAGING MIRRORS `changes` IN BOTH DIRECTIONS — cursor is the ordinal as a decimal string,
    /// `after` EXCLUSIVE, `from` inclusive, and the reply carries `protocol.cursor` / `head`. The
    /// ordinal filter and the limit are pushed into SQL rather than applied after the fetch, so a
    /// long history does not cross the wire to be discarded.
    ///
    /// The first cut accepted the paging inputs and returned NO cursor, making the read
    /// UNRESUMABLE (bdp-rs#4, across all nine subjects). `revisions` is snapshot-style, so
    /// the envelope cursor is the ONLY resumption mechanism — `Resource` carries no ordinal by
    /// design, so a client cannot derive one. `limit + 1` is fetched to learn whether more remains
    /// without a second round trip.
    async fn revisions(&self, resource: &ResourceId, selector: Option<&Selector>, page: Page)
        -> Result<BdpResult<Vec<Resource>>, BdpError> {
        resource.require_unpinned("resource")?;
        // `from` is pull-only (#470): a snapshot read refuses it rather than resuming by it.
        page.reject_from("revisions")?;
        // A SELECTOR IS REFUSED, NOT IGNORED (bdp-rs#5). `RevisionsCaps` is empty, so no
        // scope can advertise one, and of the three available answers accepting-and-ignoring is
        // the worst: refusing tells the caller to shrink the request, honouring does what was
        // asked, and accepting leaves them unable to tell a projection they asked for from one
        // they did not get — which surfaces as a performance mystery rather than an error.
        //
        // The first cut had this guard ONLY in the protocol layer, so the refusal was
        // transport-dependent: every protocol and mixed subject refused correctly while
        // `direct` accepted. `Subject` is a blanket impl over `BdpScope` precisely so in-process
        // driving is supported, which makes the trait — not the binding — the place a guarantee
        // like this has to live. Caught by one store behind two transports; a direct-only suite
        // would have found it and a protocol-only suite would have called it conformant.
        if selector.is_some() {
            // `RevisionsCaps.selector` is `false` on this scope, so a selector is refused on the
            // advertised-false guard and the caller omits `select`: 400 `invalid-parameter`, not 422
            // (ea2495c6 + ae703386, PR #460; core.lumen:1457). `revisions` declares [400,404] and
            // never 422, so the old code answered a status its own operation does not declare.
            return Err(BdpError::InvalidParameter {
                param: "select".into(),
                detail: "revisions advertises no selector (RevisionsCaps.selector is false); re-send \
                         without `select`"
                    .into(),
            });
        }
        let scope = self.scope_name.clone();
        let id = resource.id.0.to_string();
        let after: i64 = match (&page.after, &page.from) {
            (Some(c), _) => std::str::from_utf8(&c.0)
                .ok()
                .and_then(|s| s.parse().ok())
                .ok_or_else(|| BdpError::CursorExpired(c.clone()))?,
            (None, Some(o)) => o.0 as i64 - 1,
            (None, None) => 0,
        };
        let limit = page.limit.unwrap_or(100) as i64;

        // EXISTENCE IS ASKED SEPARATELY, and it has to be: the paged query below can return zero
        // rows for an id that exists (a page past the end, or a history of nothing but tombstones),
        // so an empty result cannot stand in for `NotFound`. Collapsing the two would make a
        // never-existing id and a fully-retired one indistinguishable — the distinction `delete` is
        // terminal rests on.
        let exists: i64 = self
            .client
            .query_one("select count(*) from resources where scope=$1 and id=$2", &[&scope, &id])
            .await
            .map_err(be)?
            .get(0);
        if exists == 0 {
            return Err(BdpError::NotFound(resource.clone()));
        }

        // `ordinal` is appended LAST so the positional indices `resource_from_row` reads (0..=9)
        // are untouched. `limit + 1` tells us whether a further page exists; the extra row is
        // dropped rather than returned.
        let probe = limit + 1;
        let rows = self
            .client
            .query(
                &format!(
                    "select {ENVELOPE_COLS}, ordinal \
                     from resources where scope=$1 and id=$2 and ordinal>$3 \
                     order by ordinal asc limit $4"
                ),
                &[&scope, &id, &after, &probe],
            )
            .await
            .map_err(be)?;
        let more = rows.len() as i64 > limit;
        let kept = rows.iter().take(limit as usize);
        let mut last_ordinal = after;
        let mut out = Vec::new();
        for row in kept {
            last_ordinal = row.get::<_, i64>(11);
            out.push(resource_from_row(&resource.scope, &resource.id, row));
        }
        Ok(BdpResult::ok(out).with_protocol(ProtocolMeta {
            cursor: Some(Cursor(Bytes::from(last_ordinal.to_string()))),
            head: Some(!more),
            ..Default::default()
        }))
    }

    /// resources matching `filter` (current-state): `revisions=false` emits each one's current
    /// representation; `revisions=true` emits every non-tombstone revision oldest-first. (A fully
    /// deleted resource isn't exported — a true full-history backup is a later pass.)
    async fn export(&self, filter: &Filter, selector: Option<&Selector>, revisions: bool, page: Page)
        -> Result<BdpResult<Vec<ExportRecord>>, BdpError> {
        Ok(self.export_cut(filter, selector, revisions, page, false).await?.1)
    }

    /// import — replay a record stream into THIS scope. `SetCurrent` writes each record as current
    /// state in one atomic apply (a revision-stream collapses to its final state, minting fresh
    /// history — that is SetCurrent). `HistoryRestore` (rebuild the original rev chain) isn't wired
    /// yet, so the Import capability advertises `history_restore: false`.
    /// import — replay a record stream as current state, acknowledged per record. Mirrors inmem,
    /// including every decision; see that implementation for the reasoning, which is identical and
    /// deliberately not restated twice.
    ///
    /// ONE-SHOT (no advertised `window`), so the ack is already `complete` with `credit: 0`. The
    /// dedup existence probe is one SQL round trip per record rather than a batched pre-query,
    /// which is honest for a bulk path that is not yet resumable and is the first thing to batch
    /// when resume lands.
    async fn import(&self, records: &[ExportRecord], strategy: ImportStrategy)
        -> Result<BdpResult<ImportAck>, BdpError> {
        // A projected stream is refused before anything is applied.
        reject_projected_restore(records)?;
        if strategy.id_root.is_some() {
            // `idRoot` is a caller field this scope does not offer. No smaller stream succeeds —
            // the caller drops `idRoot` — so 400 `invalid-parameter`, not 422 (ea2495c6 + ae703386, PR #460).
            return Err(BdpError::InvalidParameter {
                param: "idRoot".into(),
                detail: "id remapping is not implemented; rc1 does not fix the join semantics, so \
                         this scope declines rather than inventing ids. Re-send without `idRoot`."
                    .into(),
            });
        }
        if ExportRecord::implies_history_restore(records) {
            // NOT 405/501: `import` IS an offered primitive, so `capability-not-supported` is the
            // wrong register — that is the answer for an op a scope does not offer at all. What is
            // not offered here is a MODE of a present op. ae703386 (PR #460, 2026-11-27) settled
            // that collision on the FIXABILITY axis and kept this half of the old reasoning: an
            // un-offered PRIMITIVE is 405, an advertised-false OPTION on an offered primitive is
            // 400 `invalid-parameter`.
            //
            // What a DIFFERENT commit overturned is the other half, and the distinction matters
            // because it is two rulings and not one: ea2495c6 (2026-11-26 13:19 -0800) wrote D.8's
            // 422 MEMBERSHIP TEST — a fault belongs at 422 iff shrinking the request fixes it.
            // This read the advertise/enforce dual as putting the enforce side at `limit-exceeded`;
            // no smaller history stream is accepted here, so 422 was the wrong register. ae703386
            // mentions 422 zero times; it settles 405-vs-400, not 422-vs-400.
            //
            // CAVEAT, RAISED AS AN OPEN SPEC QUESTION: rc1 removed the caller's history mode field, so
            // `historyRestore` is a capability field and NOT a wire parameter. `param` names it
            // for lack of anything the caller actually sends; if `param` is meant strictly as a
            // wire parameter, this cell needs its own answer.
            return Err(BdpError::InvalidParameter {
                param: "historyRestore".into(),
                detail: "this scope advertises `historyRestore: false`; it sets current state and \
                         cannot rebuild a revision chain. Send current state instead of history."
                    .into(),
            });
        }
        ExportRecord::check_terminated(records)
            .map_err(|detail| BdpError::Unprocessable(format!("import: {detail}")))?;

        let scope_du = Scope::Named(ScopeName(self.scope_name.clone().into()));
        let mut writes = Vec::new();
        let mut results = Vec::new();
        let mut tallies = ImportReport::default();
        let mut ordinal = 0u64;

        for rec in records {
            ordinal += 1;
            let ord = Ordinal(ordinal);
            // Framing lines consume positions but do not increment resource tallies.
            let ExportRecord::Record(res) = rec else {
                results.push(ImportResult::Accepted { ordinal: ord });
                continue;
            };
            let id = res.id.id.0.to_string();
            // A live record over a retired id is rejected on its own, and the load goes on.
            if res.retired != Some(true)
                && self.head(&self.scope_name, &id).await?.is_some_and(|h| h.op == "delete")
            {
                let target = ResourceId::head(scope_du.clone(), res.id.id.clone());
                let (result, conflict) = ImportConflict::retired(ord, target);
                results.push(result);
                tallies.conflicts.push(conflict);
                continue;
            }
            if strategy.dedup {
                let present: i64 = self
                    .client
                    .query_one(
                        "select count(*) from resources where scope=$1 and id=$2 and op<>'delete'",
                        &[&self.scope_name, &id],
                    )
                    .await
                    .map_err(be)?
                    .get(0);
                if present > 0 {
                    tallies.skipped += 1;
                    results.push(ImportResult::Deduped { ordinal: ord });
                    continue;
                }
            }
            // A TOMBSTONE RECORD MINTS A TOMBSTONE; it is not written as a null body. rc2
            // (core.lumen#import): "A TOMBSTONE record (`retired: true`, `body: null`) is applied
            // by MINTING the tombstone revision in commit order — history-restore replays a
            // `delete` at that point, not a `create`/`put` of a null body — and a current-state
            // import of a tombstone leaves the id retired."
            //
            // Putting the record verbatim would store a LIVE revision whose body is `null` and
            // leave the id readable, so export-then-import would quietly resurrect every retired
            // resource as a live one serving null. The round-trip LOOKED lossless because until
            // rc2 added `retired` nothing in the stream distinguished the two, so there was no
            // way for this to be wrong — and now there is.
            if res.retired == Some(true) {
                writes.push(Write::Delete { target: ResourceId::head(scope_du.clone(), res.id.id.clone()), guards: Guards::default() });
                tallies.imported += 1;
                results.push(ImportResult::Accepted { ordinal: ord });
                continue;
            }
            writes.push(Write::Put {
                target: ResourceId::head(scope_du.clone(), res.id.id.clone()),
                body: CreateBody {
                    authority: res.authority.clone(),
                    r#type: res.r#type.clone(),
                    body: res.body.clone(),
                    metadata: res.metadata.clone(),
                },
                guards: Guards::default(),
            });
            tallies.imported += 1;
            results.push(ImportResult::Accepted { ordinal: ord });
        }

        if !strategy.dry_run {
            self.commit(&writes, true).await?;
        }
        Ok(BdpResult::ok(ImportAck {
            accepted_through: Ordinal(ordinal),
            credit: 0,
            retry_after: None,
            results,
            complete: true,
            tallies,
        }))
    }

    async fn apply(&self, writes: &[Write]) -> Result<BdpResult<Vec<ResourceId>>, BdpError> {
        let (rs, transaction) = self.commit(writes, false).await?;
        Ok(BdpResult::ok(rs).with_protocol(ProtocolMeta { transaction, ..Default::default() }))
    }

    /// list — current resources in this scope (latest-rev-per-id, not deleted) matching a flat
    /// `Filter`, as pinned refs. The filter lowers to one SQL `WHERE` over the current-state
    /// CTE; `distinct on (id) ... order by ordinal desc` is the latest-rev projection.
    async fn list(&self, filter: &Filter, selector: Option<&Selector>, page: Page) -> Result<BdpResult<Vec<Resource>>, BdpError> {
        // THE REFUSAL LIVES HERE, NOT IN THE BINDING. It was HTTP-only, so `direct` subjects
        // accepted and ignored a selector while every `protocol` subject refused one — the same
        // transport-dependent guarantee bdp-rs#5 was. Reads `ListCaps.selector` from this scope's
        // own advertisement, so a scope that later offers one stops refusing by changing its
        // capabilities rather than by someone remembering to delete this line.
        reject_unsupported_selector(SelectorSite::List, selector, &self.capabilities())?;
        // `from` is pull-only (#470): a snapshot read refuses it rather than resuming by it.
        page.reject_from("list")?;
        // One grammar, one validation (2026-11-27): a field path's first segment must
        // name an addressable root. Faults `invalid-parameter` rather than silently no-matching or
        // falling through to the body.
        filter.validate_roots()?;
        let (stored, body) = bdp_common::split_filter(filter, self.common);
        let scope = self.scope_name.clone();
        let cols = ENVELOPE_COLS;
        let mut params: Vec<String> = vec![scope.clone()]; // $1 = scope; conditions append $2..
        let mut where_sql = String::new();
        for cond in &stored.0 {
            where_sql.push_str(" and ");
            where_sql.push_str(&list_condition_sql(cond, &mut params)?);
        }
        // `after` IS A SQL PREDICATE NOW, and that is the fix for silent row loss on a resumed
        // page. It used to be applied in Rust AFTER the query, with `limit` inside it — so the
        // window took the first `n` rows of the WHOLE set and the skip then threw them away. A
        // resumed page came back SHORT, or empty, while matches remained: `--limit 1 --cursor <2nd
        // id>` returned nothing and every paged walk over this store ended at row one, reporting
        // 200 the whole way. The old comment here reasoned that pushing `after` down "would need
        // the window and the cursor to agree across two expressions, and getting that wrong
        // silently drops rows". The hazard was real and the conclusion was backwards: in ONE
        // expression they agree by construction, because SQL applies the predicate before the
        // window. Found by `query/list-walks-to-exhaustion`, which walks to the end — the
        // single-page case this store passed for weeks cannot see it.
        if let Some(c) = &page.after {
            params.push(String::from_utf8_lossy(&c.0).to_string());
            where_sql.push_str(&format!(" and id > ${}", params.len()));
        }
        // ONE MORE THAN THE WINDOW, as `revisions` already does with its `probe`: the extra row is
        // how this learns whether anything REMAINS, instead of inferring it from a filled limit.
        // A final page that exactly fills `limit` is indistinguishable from a truncated one, so the
        // heuristic reported `head: false` at the end of every exact-fit walk.
        let limit_sql = page.limit.filter(|_| body.0.is_empty()).map(|n| format!(" limit {}", n as u64 + 1)).unwrap_or_default();
        let sql = format!(
            // `*`, NOT AN EXPLICIT COLUMN LIST, and that is the fix for a bug this query has now
            // had twice. A filter condition becomes SQL over whatever columns `pg_path` lowers the
            // addressed root to, so the CTE must expose every column any root can reach. The list
            // was `id, rev, op, properties, metadata` while only `body`/`metadata` were reachable;
            // the 0.2.3 pass made `type`/`authority` addressable and had to add `kind, type_scope,
            // type_id`; #468 made the whole nine-member envelope addressable and the same omission
            // came back for `created_at`, `committed_at` and `prev_rev` — a filter on `["createdAt"]`
            // failed with `column "created_at" does not exist`, a bare SQL error rather than a miss.
            //
            // An explicit list has to be widened in lockstep with `pg_path` every time the root set
            // grows, with nothing connecting the two, and the failure is loud but late — it needs a
            // case that addresses the new root, which is precisely what did not exist either time.
            // `*` removes the coupling: the CTE exposes the table, and `pg_path` decides what to
            // reach for.
            //
            // THE OUTER SELECT NOW PROJECTS THE WHOLE ENVELOPE, not `id, rev`: bdp#487 pins
            // `list`'s 200 to `ResourcePage`, whose items are `Resource`. `id` IS APPENDED LAST,
            // after `cols`, for the reason `revisions` appends `ordinal` last — `resource_from_row`
            // reads positions 0..=9 and prepending a column would silently shift every one of
            // them, which types as `rev` reading an id and no compiler complaint.
            "with current as ( \
                select distinct on (id) * \
                from resources where scope = $1 order by id, ordinal desc \
             ) select {cols}, id from current where op <> 'delete'{where_sql} order by id{limit_sql}"
        );
        let refs: Vec<&(dyn tokio_postgres::types::ToSql + Sync)> =
            params.iter().map(|s| s as &(dyn tokio_postgres::types::ToSql + Sync)).collect();
        let rows = self.client.query(&sql, &refs).await.map_err(be)?;
        let scope_du = Scope::Named(ScopeName(scope.clone().into()));
        let mut out: Vec<Resource> = rows
            .iter()
            .map(|r| {
                // Position 10 — the appended `id`. The same helper `get` and `revisions` use, so a
                // listed resource and the same resource read on its own are built by one builder.
                resource_from_row(&scope_du, &Id(r.get::<_, String>(11).into()), r)
            })
            .collect();
        if self.common && scope == self.scope_name {
            bdp_common::decorate_page(&self.common_snapshot().await?, &mut out, &body)?;
        }
        // The probe row is the EVIDENCE that more remains, so `truncated` is measured rather than
        // guessed; it is dropped before the page goes out. The cursor is the last id EMITTED
        // (after the drop), which is what `after` above resumes strictly past.
        let truncated = page.limit.is_some_and(|n| out.len() as u64 > n as u64);
        if truncated {
            out.truncate(page.limit.unwrap_or(0) as usize);
        }
        let cursor = if truncated {
            out.last().map(|r| Cursor(Bytes::from(r.id.id.0.to_string().into_bytes())))
        } else {
            None
        };
        Ok(BdpResult::ok(out).with_protocol(ProtocolMeta {
            cursor,
            head: Some(!truncated),
            ..Default::default()
        }))
    }

    /// changes — the scope's changefeed: the `resources` append-log tailed by a cursor. Resume
    /// `after` a cursor (exclusive) XOR `from` an ordinal (inclusive); `head` = caught up to the
    /// live edge. Each log row is one committed change; create/update carry the full post-image,
    /// delete carries top-level provenance (no body). (filter/select not yet wired.)
    async fn changes(
        &self,
        page: Page,
        filter: Option<&Filter>,
        selector: Option<&Selector>,
    ) -> Result<BdpResult<Vec<ChangeEvent>>, BdpError> {
        // A SELECTOR IS REFUSED, NOT IGNORED — the same defect as bdp-rs#5 on `revisions`, in the
        // one other place it is ISOLATED. `ChangesCaps { selector: false }` is advertised here, so
        // accepting one leaves a caller unable to tell a projection they asked for from one they
        // did not get. Refused at the TRAIT, because `Subject` is a blanket impl over `BdpScope`
        // and in-process driving is a supported path, so a guard in the binding alone makes the
        // guarantee transport-dependent.
        page.positive_limit()?;
        if selector.is_some() {
            return Err(BdpError::InvalidParameter {
                param: "select".into(),
                detail: "this changefeed does not support `select`; re-send without it".into(),
            });
        }
        if filter.is_some() {
            return Err(BdpError::InvalidParameter {
                param: "where".into(),
                detail: "this changefeed does not support `where`; re-send without it".into(),
            });
        }
        Ok(self.change_log(page).await?.resource_events())
    }

    async fn reserve_call(&self, key: &[u8;32]) -> Result<CallReservation,BdpError> {
        let params: &[&(dyn tokio_postgres::types::ToSql + Sync)] = &[&self.scope_name, &&key[..]];
        if self.client.execute(
            "insert into bdp_call_replay(scope, invocation) values ($1,$2) on conflict do nothing", params
        ).await.map_err(be)? == 1 {
            return Ok(CallReservation::Reserved);
        }
        let row = self.client.query_one(
            "select result from bdp_call_replay where scope=$1 and invocation=$2", params
        ).await.map_err(be)?;
        Ok(CallReservation::Existing(row.get::<_,Option<Vec<u8>>>(0).map(|v|RawJson(v.into()))))
    }

    async fn finish_call(&self, key: &[u8;32], result: RawJson) -> Result<(),BdpError> {
        self.client.execute(
            "update bdp_call_replay set result=$3 where scope=$1 and invocation=$2 and result is null",
            &[&self.scope_name, &&key[..], &&result.0[..]],
        ).await.map_err(be)?;
        Ok(())
    }

    async fn append_call_frame(&self, fields: RawJson) -> Result<(), BdpError> {
        let json = std::str::from_utf8(&fields.0).map_err(|e| BdpError::Backend(e.to_string()))?;
        self.client.execute(
            "insert into bdp_call_frames(scope, transaction_id, fields)
             select $1, $2, $3::text::jsonb from pg_advisory_xact_lock(hashtextextended($1, 623))",
            &[&self.scope_name, &Uuid::new_v4().to_string(), &json],
        ).await.map_err(be)?;
        Ok(())
    }

    async fn change_log(&self, page: Page) -> Result<BdpResult<Vec<ChangeRecord>>, BdpError> {
        page.positive_limit()?;
        let scope = self.scope_name.clone();
        let after: i64 = match (&page.after, &page.from) {
            (Some(c), _) => std::str::from_utf8(&c.0)
                .ok()
                .and_then(|s| s.parse().ok())
                .ok_or_else(|| BdpError::CursorExpired(c.clone()))?,
            (None, Some(o)) => o.0 as i64 - 1,
            (None, None) => 0,
        };
        let limit = page.limit.unwrap_or(100) as i64;
        let rows = self
            .client
            .query(
                "select ordinal, id, rev, op, kind, type_scope, type_id, properties::text, metadata::text, \
                        created_at::text, committed_at::text, prev_rev, transaction, null::text as frame, provenance->>'inception' as inception
                 from resources where scope = $1 and ordinal > $2
                 union all
                 select ordinal, null, null, null, null, null, null, null, null,
                        null, committed_at::text, null, transaction_id, fields::text, null
                 from bdp_call_frames where scope = $1 and ordinal > $2
                 order by ordinal limit $3",
                &[&scope, &after, &limit],
            )
            .await
            .map_err(be)?;
        let mut last_ordinal = after;
        let mut events = Vec::with_capacity(rows.len());
        for row in &rows {
            let ordinal: i64 = row.get(0);
            last_ordinal = ordinal;
            if let Some(fields) = row.get::<_, Option<String>>(13) {
                events.push(ChangeRecord::CallFrame {
                    ordinal: ordinal as u64, at: rfc3339(&row.get::<_, String>(10)),
                    transaction: row.get(12), fields: RawJson(Bytes::from(fields)),
                });
                continue;
            }
            let id: String = row.get(1);
            let rev: String = row.get(2);
            let op_s: String = row.get(3);
            let kind: String = row.get(4);
            let type_scope: Option<String> = row.get(5);
            let type_id: Option<String> = row.get(6);
            let properties: Option<String> = row.get(7);
            let metadata: Option<String> = row.get(8);
            let created_at: String = row.get(9);
            let committed_at: String = row.get(10);
            let prev: Option<String> = row.get(11);
            let txn: String = row.get(12);

            let subject = ResourceId::pinned(Scope::Named(ScopeName(scope.clone().into())), Id(id.into()), Rev(rev.into()));
            let op = match op_s.as_str() {
                // A revive is a create to a consumer that dropped the resource on delete;
                // `inception: revive` tells the two apart.
                "create" | "revive" => ChangeOp::Create,
                "delete" => ChangeOp::Delete,
                _ => ChangeOp::Update,
            };
            let kind_k = Kind(kind.into());
            let prov = Provenance {
                principals: vec![],
                inception: inception_of(row.get("inception")),
                committed_at: Timestamp(rfc3339(committed_at.as_str()).into()),
                message: None,
                previous_revision: prev.map(|p| Rev(p.into())),
            };
            let (content, top_prov) = if op == ChangeOp::Delete {
                (None, Some(prov)) // tombstone: provenance rides top-level (no post-image)
            } else {
                let authority = type_id
                    .filter(|t| !t.is_empty())
                    .map(|tid| ResourceId { scope: scope_from_opt(type_scope), id: Id(tid.into()), rev: None });
                let rep = Resource {
                    id: subject.clone(),
                    authority,
                    r#type: kind_k.clone(),
                    body: RawJson(Bytes::from(properties.unwrap_or_default().into_bytes())),
                    metadata: metadata
                        .filter(|m| !m.is_empty() && m != "{}")
                        .map(|m| RawJson(Bytes::from(m.into_bytes()))),
                    provenance: Some(prov), // rides in the post-image
                    created_at: Some(Timestamp(rfc3339(created_at.as_str()).into())),
                    storage_class: Some(StorageClass::Durable),
                    // Reached only on the non-Delete arm above, so never a tombstone.
                    retired: None,
                };
                (Some(ChangeContent::Full { representation: rep }), None)
            };
            events.push(ChangeRecord::Resource(ChangeEvent {
                ordinal: Ordinal(ordinal as u64),
                at: Timestamp(rfc3339(committed_at.as_str()).into()),
                subject,
                subject_kind: Some(kind_k),
                op,
                content,
                cause: Some(Cause(txn.clone().into())),
                transaction: Transaction(txn.into()),
                caused_by: None,
                provenance: top_prov,
            }));
        }
        let head = (rows.len() as i64) < limit;
        let cursor = Cursor(Bytes::from(last_ordinal.to_string()));
        Ok(BdpResult::ok(events).with_protocol(ProtocolMeta { cursor: Some(cursor), head: Some(head), ..Default::default() }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CONN: &str = "host=localhost port=5433 user=postgres password=bdp dbname=bdp";

    /// A v0.2.3 write envelope: `type` is the type PATH, `authority` names who defines it, and the
    /// payload goes in `body` (pre-0.2.3 these were `kind` / a type-ref `type` / `properties`).
    fn body(kind: &str, props: &str) -> CreateBody {
        CreateBody {
            authority: Some(ResourceId::head(Scope::Named(ScopeName("types".into())), Id(kind.into()))),
            r#type: Kind(kind.into()),
            body: RawJson(Bytes::from(props.to_string())),
            metadata: None,
        }
    }

    pub(super) async fn reopen(scope: &PgScope) -> PgScope {
        let conn = std::env::var("BDP_PG").unwrap_or_else(|_| CONN.into());
        PgScope::connect(&conn, scope.scope_name.clone()).await.unwrap()
    }

    pub(super) async fn scope() -> PgScope {
        let conn = std::env::var("BDP_PG").unwrap_or_else(|_| CONN.into());
        PgScope::connect(&conn, format!("test-{}", Uuid::new_v4())).await.unwrap()
    }

    #[tokio::test]
    async fn racing_guards_commit_once_and_replay_reservations_survive_reopen() {
        let a = scope().await;
        let conn = std::env::var("BDP_PG").unwrap_or_else(|_| CONN.into());
        let b = PgScope::connect(&conn, a.scope_name.clone()).await.unwrap();
        let id = ResourceId::head(Scope::This, Id("race".into()));
        let first = a.put(id.clone(), body("note","{}"), Guards::default()).await.unwrap().value.unwrap();
        let guard = Guards::if_revision(first.rev.unwrap());
        let (left, right) = tokio::join!(
            a.put(id.clone(), body("note",r#"{"version":1}"#), guard.clone()),
            b.put(id.clone(), body("note",r#"{"version":2}"#), guard),
        );
        assert_ne!(left.is_ok(), right.is_ok(), "{left:?} {right:?}");
        assert_eq!(a.revisions(&id,None,Page::default()).await.unwrap().value.unwrap().len(),2);
        let key = [42;32];
        assert!(matches!(a.reserve_call(&key).await.unwrap(), CallReservation::Reserved));
        assert!(matches!(b.reserve_call(&key).await.unwrap(), CallReservation::Existing(None)));
        a.finish_call(&key,RawJson("{}".into())).await.unwrap();
        let reopened=PgScope::connect(&conn,a.scope_name.clone()).await.unwrap();
        assert!(matches!(reopened.reserve_call(&key).await.unwrap(), CallReservation::Existing(Some(_))));
    }

    /// `rfc3339_sql` RENDERS THE SAME LITERALS `rfc3339` DOES — asserted against literals, in SQL.
    ///
    /// The filter path lowers `created_at` through `rfc3339_sql` while the read path normalizes
    /// `created_at::text` through `rfc3339`, and the grid case that exercises a `["createdAt"]`
    /// filter takes its expected value FROM A READ. That case therefore proves the two paths AGREE;
    /// it cannot prove either is right, because the expectation comes from one of the two things
    /// under test. Two paths rendering a timestamp wrongly in the same way pass it.
    ///
    /// Until this test, the only absolute anchor was on the READ side — `rfc3339`'s literal-valued
    /// unit tests — so the filter was pinned only transitively, through a dependency living in
    /// another crate's test module where nobody editing it could see what rested on it. This gives
    /// the SQL side its own anchor, against the same literals, so neither side's correctness is
    /// contingent on the other's test surviving.
    ///
    /// `SET TIME ZONE 'UTC'` because `::text` renders a `timestamptz` in the SESSION timezone, which
    /// is also why the read path's own normalization starts from `::text` on the same connection:
    /// both sides inherit one timezone rather than re-deriving it. Pinning it here makes the
    /// assertion deterministic without changing what is being tested, the transformation.
    #[tokio::test]
    async fn rfc3339_sql_matches_rfc3339_on_literals() {
        let s = scope().await;
        s.client.batch_execute("set time zone 'UTC'").await.unwrap();
        let expr = rfc3339_sql("ts");
        for (input, want) in [
            ("2026-11-23 17:17:01.352115+00", "2026-11-23T17:17:01.352115Z"),
            ("2026-11-23 17:17:01+00", "2026-11-23T17:17:01Z"),
        ] {
            // `$1::text::timestamptz`, not `$1::timestamptz`: the single cast makes postgres infer
            // the PARAMETER as a timestamptz and reject a Rust `&str` outright. Going through
            // `text` keeps the literal a string on the wire and does the parsing server-side, which
            // is also what a stored row's value went through.
            let sql = format!("select {expr} from (select $1::text::timestamptz as ts) t");
            let row = s.client.query_one(&sql, &[&input]).await.unwrap();
            let got: String = row.get(0);
            assert_eq!(
                got, want,
                "rfc3339_sql({input:?}) rendered {got:?}; `rfc3339` renders the same input as \
                 {want:?} in its own unit test. The filter and the read must produce ONE string \
                 for one instant — v0 `compare` is lexical, so a client round-tripping its own \
                 read matches nothing when they differ"
            );
            // ...and the Rust side agrees on the same literal, which is what makes the grid case's
            // agreement check meaningful rather than circular.
            assert_eq!(rfc3339(input), want, "the read path's anchor, restated beside the SQL one");
        }
    }

    #[tokio::test]
    async fn put_get_roundtrip() {
        let s = scope().await;
        let id = Id("t1".into());
        let w = s.put(ResourceId::head(Scope::This, id.clone()), body("Task", r#"{"status":"open"}"#), Guards::default()).await.unwrap();
        assert!(w.value.is_some() && !w.not_implemented);
        let got = s.get(&ResourceId::head(Scope::This, id.clone()), None).await.unwrap();
        match got.value.unwrap() {
            Resource { r#type: kind, body: properties, .. } => {
                assert_eq!(kind.0.as_ref(), "Task");
                assert!(String::from_utf8_lossy(&properties.0).contains("open"));
            }
        }
    }

    #[tokio::test]
    async fn create_allocates_id_then_resolves() {
        let s = scope().await;
        let w = s.create(None, body("Task", "{}")).await.unwrap();
        let reference = w.value.unwrap();
        // server allocated a non-empty id
        assert!(!reference.id.0.is_empty());
        let got = s.get(&ResourceId::head(Scope::This, reference.id.clone()), None).await.unwrap();
        assert!(matches!(got.value, Some(Resource { .. })));
    }

    #[tokio::test]
    async fn create_existing_id_is_identity_taken() {
        let s = scope().await;
        let id = Id("dup".into());
        s.create(Some(RequestedId::Exact(id.clone())), body("Task", "{}")).await.unwrap();
        // re-creating a client-proposed id that already exists is an EXISTENCE conflict (409),
        // not a payload error and not a declared-constraint violation.
        let again = s.create(Some(RequestedId::Exact(id.clone())), body("Task", "{}")).await;
        assert!(matches!(again, Err(BdpError::IdentityTaken(_))), "re-create same id -> IdentityTaken; got {again:?}");
    }

    /// 0.2.3: DELETION IS TERMINAL. A retired id is never reused and never revived, so a `put` over
    /// a tombstone faults `IdentityTaken` instead of resurrecting the identity as a fresh create
    /// (what this backend did pre-0.2.3). The id stays retired and still reads `Erased` (410),
    /// distinct from a never-used id's `NotFound` (404).
    #[tokio::test]
    async fn put_after_delete_splits_410_from_409_on_the_guard() {
        let s = scope().await;
        let id = Id("rev1".into());
        let t = || ResourceId::head(Scope::This, id.clone());
        s.put(t(), body("Task", r#"{"n":1}"#), Guards::default()).await.unwrap();
        s.delete(t(), Guards::default()).await.unwrap();
        // BARE put over the tombstone: the resource is gone, so 410.
        let bare = s.put(t(), body("Task", r#"{"n":2}"#), Guards::default()).await;
        assert!(matches!(bare, Err(BdpError::Erased { .. })), "bare put over a tombstone is Erased; got {bare:?}");
        // The SAME write under `ifAbsent` claims the name, so it is id-taken rather than gone — the
        // guard discriminates, not the operation.
        let claiming = s.put(t(), body("Task", r#"{"n":2}"#), Guards::if_absent()).await;
        assert!(
            matches!(claiming, Err(BdpError::IdentityTaken(_))),
            "put under ifAbsent over a spent id is IdentityTaken; got {claiming:?}"
        );
        let read = s.get(&t(), None).await;
        assert!(matches!(read, Err(BdpError::Erased { .. })), "stays a tombstone; got {read:?}");
        let missing = s.get(&ResourceId::head(Scope::This, Id("never-used".into())), None).await;
        assert!(matches!(missing, Err(BdpError::NotFound(_))), "unused id is 404; got {missing:?}");
        // create over the retired id is the same fault — one id-taken handler.
        let c = s.create(Some(RequestedId::Exact(id.clone())), body("Task", "{}")).await;
        assert!(matches!(c, Err(BdpError::IdentityTaken(_))), "got {c:?}");
    }

    #[tokio::test]
    async fn put_with_revive_continues_the_deleted_history() {
        let s = scope().await;
        let t = || ResourceId::head(Scope::This, Id("rv".into()));
        let revive = || Guards { revive: true, ..Default::default() };
        s.put(t(), body("Task", r#"{"n":1}"#), Guards::default()).await.unwrap();
        let tombstone = s.delete(t(), Guards::default()).await.unwrap().value.unwrap();
        let claiming = Guards { if_absent: true, ..revive() };
        let got = s.put(t(), body("Task", r#"{"n":2}"#), claiming).await;
        assert!(matches!(got, Err(BdpError::IdentityTaken(_))), "got {got:?}");

        s.put(t(), body("Task", r#"{"n":2}"#), revive()).await.unwrap();
        let read = s.get(&t(), None).await.unwrap().value.unwrap();
        let prov = read.provenance.unwrap();
        assert_eq!(prov.inception, Inception::Revive);
        assert_eq!(prov.previous_revision, tombstone.rev);

        // The filter path renders `inception` the way a read does.
        let by_inception = Filter(vec![ListCondition::Compare {
            field: FieldPath(vec!["provenance".into(), "inception".into()]),
            op: CompareOp::Eq,
            value: RawJson(Bytes::from_static(br#""revive""#)),
        }]);
        let hits = s.list(&by_inception, None, Page::default()).await.unwrap().value.unwrap();
        assert_eq!(hits.len(), 1);
    }

    #[tokio::test]
    async fn a_revive_is_created_and_its_precondition_reads_the_tombstone() {
        let s = scope().await;
        let t = || ResourceId::head(Scope::This, Id("rv".into()));
        s.put(t(), body("Task", r#"{"n":1}"#), Guards::default()).await.unwrap();
        s.delete(t(), Guards::default()).await.unwrap();
        let n = || FieldPath(vec!["body".into(), "n".into()]);
        let revive_if = |c: ListCondition| Guards {
            revive: true,
            precondition: Some(Filter(vec![c])),
            ..Default::default()
        };
        let got = s.put(t(), body("Task", "{}"), revive_if(ListCondition::Has { field: n() })).await;
        assert!(matches!(got, Err(BdpError::PreconditionFailed { .. })), "got {got:?}");
        s.put(t(), body("Task", "{}"), revive_if(ListCondition::Missing { field: n() })).await.unwrap();

        let feed = s.changes(Page::default(), None, None).await.unwrap().value.unwrap();
        let ops: Vec<ChangeOp> = feed.iter().map(|e| e.op).collect();
        assert_eq!(ops, vec![ChangeOp::Create, ChangeOp::Delete, ChangeOp::Create]);
    }

    #[tokio::test]
    async fn an_authority_filter_compares_the_served_form() {
        let s = scope().await;
        for (id, scope, authority) in [
            ("local", Scope::This, "defs/issue"),
            ("foreign", Scope::Named(ScopeName("https://types.example/scope".into())), "defs/issue"),
            ("urn", Scope::Web, "urn:example:issue"),
        ] {
            let mut b = body("t", "{}");
            b.authority = Some(ResourceId::head(scope, Id(authority.into())));
            s.put(ResourceId::head(Scope::This, Id(id.into())), b, Guards::default()).await.unwrap();
        }
        for (value, want) in [
            (r#""http://here.example""#, "local"),
            (r#""uri""#, "urn"),
            (r#""https://types.example/scope""#, "foreign"),
        ] {
            let f = Filter(vec![ListCondition::ServedFrom {
                base: "http://here.example".into(),
                condition: Box::new(ListCondition::Compare {
                    field: FieldPath(vec!["authority".into(), "scope".into()]),
                    op: CompareOp::Eq,
                    value: RawJson(Bytes::from(value.to_string())),
                }),
            }]);
            let hits = s.list(&f, None, Page::default()).await.unwrap().value.unwrap();
            let got: Vec<&str> = hits.iter().map(|r| r.id.id.0.as_ref()).collect();
            assert_eq!(got, [want], "{value}");
        }
    }

    /// `not` over an absent member matches: the inner SQL is NULL there, not false.
    #[tokio::test]
    async fn not_matches_where_the_inner_condition_does_not() {
        let s = scope().await;
        for (id, b) in [("yes", r#"{"pinned":true}"#), ("no", r#"{"pinned":false}"#), ("unset", "{}")] {
            s.put(ResourceId::head(Scope::This, Id(id.into())), body("Task", b), Guards::default()).await.unwrap();
        }
        let not_pinned = Filter(vec![ListCondition::Not {
            condition: Box::new(ListCondition::Compare {
                field: FieldPath(vec!["body".into(), "pinned".into()]),
                op: CompareOp::Eq,
                value: RawJson(Bytes::from_static(b"true")),
            }),
        }]);
        let hits = s.list(&not_pinned, None, Page::default()).await.unwrap().value.unwrap();
        let mut ids: Vec<&str> = hits.iter().map(|r| r.id.id.0.as_ref()).collect();
        ids.sort();
        assert_eq!(ids, ["no", "unset"]);

        let guard = Guards { precondition: Some(not_pinned), ..Default::default() };
        let yes = ResourceId::head(Scope::This, Id("yes".into()));
        let got = s.put(yes, body("Task", r#"{"n":1}"#), guard).await;
        assert!(matches!(got, Err(BdpError::PreconditionFailed { .. })), "got {got:?}");
    }

    #[tokio::test]
    async fn an_inexact_number_is_refused() {
        let s = scope().await;
        let t = ResourceId::head(Scope::This, Id("n".into()));
        let got = s.put(t, body("Task", r#"{"n":18446744073709551616}"#), Guards::default()).await;
        assert!(matches!(got, Err(BdpError::Conflict(ConstraintViolation::Fidelity { .. }))), "got {got:?}");
    }

    #[tokio::test]
    async fn ordering_operators_match_only_the_operands_json_type() {
        let s = scope().await;
        for (id, v) in [
            ("s19", r#""2019""#), ("s21", r#""2021""#), ("n9", "9"), ("n10", "10"),
            ("yes", "true"), ("nul", "null"), ("obj", "{}"), ("arr", "[1]"),
        ] {
            let b = format!(r#"{{"v":{v}}}"#);
            s.put(ResourceId::head(Scope::This, Id(id.into())), body("Task", &b), Guards::default()).await.unwrap();
        }
        for (op, value, want) in [
            (CompareOp::Lt, r#""2020""#, vec!["s19"]),
            (CompareOp::Ge, r#""2020""#, vec!["s21"]),
            (CompareOp::Lt, "10", vec!["n9"]),
            (CompareOp::Ge, "9", vec!["n10", "n9"]),
            (CompareOp::Gt, "false", vec!["yes"]),
            (CompareOp::Lt, "null", vec![]),
        ] {
            let filter = Filter(vec![ListCondition::Compare {
                field: FieldPath(vec!["body".into(), "v".into()]),
                op,
                value: RawJson(Bytes::from(value.to_string())),
            }]);
            let hits = s.list(&filter, None, Page::default()).await.unwrap().value.unwrap();
            let mut ids: Vec<&str> = hits.iter().map(|r| r.id.id.0.as_ref()).collect();
            ids.sort();
            assert_eq!(ids, want, "{op:?} {value}");
        }
    }

    #[tokio::test]
    async fn a_write_equal_as_a_json_value_mints_nothing() {
        let s = scope().await;
        let t = || ResourceId::head(Scope::This, Id("eq".into()));
        let first = s.put(t(), body("Task", r#"{"n":1,"l":[100]}"#), Guards::default()).await.unwrap();
        let first = first.value.unwrap();
        let again = s.put(t(), body("Task", r#"{"l":[1e2],"n":1.0}"#), Guards::default()).await.unwrap();
        assert_eq!(again.value.unwrap().rev, first.rev);
        let patch = JsonPatch(RawJson(Bytes::from_static(br#"[{"op":"replace","path":"/body/n","value":1}]"#)));
        let patched = s.patch(t(), patch, Guards::default()).await.unwrap();
        assert_eq!(patched.value.unwrap().rev, first.rev);
        let events = s.changes(Page::default(), None, None).await.unwrap().value.unwrap();
        assert_eq!(events.len(), 1);

        let real = s.put(t(), body("Task", r#"{"n":2,"l":[100]}"#), Guards::default()).await.unwrap();
        assert_ne!(real.value.unwrap().rev, first.rev);
    }

    #[tokio::test]
    async fn an_ad_hoc_type_is_never_a_subtype_of_a_core_type() {
        let s = scope().await;
        let adhoc = CreateBody { authority: None, ..body("channel/custom", "{}") };
        s.put(ResourceId::head(Scope::This, Id("adhoc".into())), adhoc, Guards::default()).await.unwrap();
        s.put(ResourceId::head(Scope::This, Id("declared".into())), body("channel/custom", "{}"), Guards::default()).await.unwrap();
        let is_a = Filter(vec![ListCondition::IsType { r#type: TypeRef::bare("channel"), r#match: TypeMatch::IsA }]);
        let hits = s.list(&is_a, None, Page::default()).await.unwrap().value.unwrap();
        let ids: Vec<&str> = hits.iter().map(|r| r.id.id.0.as_ref()).collect();
        assert_eq!(ids, ["declared"]);
    }

    #[tokio::test]
    async fn equality_is_by_json_value_not_by_text() {
        let s = scope().await;
        for (id, b) in [("num", r#"{"v":1}"#), ("str", r#"{"v":"1"}"#), ("none", "{}")] {
            s.put(ResourceId::head(Scope::This, Id(id.into())), body("t", b), Guards::default()).await.unwrap();
        }
        for (op, value, ids) in [
            (CompareOp::Eq, "1", vec!["num"]),
            (CompareOp::Eq, "1.0", vec!["num"]),
            (CompareOp::Eq, r#""1""#, vec!["str"]),
            (CompareOp::Ne, "1", vec!["str"]),
            (CompareOp::In, r#"[1,2]"#, vec!["num"]),
            (CompareOp::In, "[]", vec![]),
        ] {
            let f = Filter(vec![ListCondition::Compare {
                field: FieldPath(vec!["body".into(), "v".into()]),
                op,
                value: RawJson(Bytes::from(value.to_string())),
            }]);
            let hits = s.list(&f, None, Page::default()).await.unwrap().value.unwrap();
            let got: Vec<&str> = hits.iter().map(|r| r.id.id.0.as_ref()).collect();
            assert_eq!(got, ids, "{op:?} {value}");
        }
    }

    /// `in` matches any element by JSON value; bd's `--metadata-field` depends on it.
    #[tokio::test]
    async fn in_with_a_mixed_array_matches_each_element_by_json_value() {
        let s = scope().await;
        for (id, v) in [
            ("num", "1"),
            ("num_text", r#""1""#),
            ("flag", "true"),
            ("flag_text", r#""true""#),
            ("nil", "null"),
            ("nil_text", r#""null""#),
            ("other", "2"),
        ] {
            let mut b = body("t", "{}");
            b.metadata = Some(RawJson(Bytes::from(format!(r#"{{"n":{v}}}"#))));
            s.put(ResourceId::head(Scope::This, Id(id.into())), b, Guards::default()).await.unwrap();
        }
        for (value, ids) in [
            (r#"["1",1]"#, ["num", "num_text"]),
            (r#"["true",true]"#, ["flag", "flag_text"]),
            (r#"["null",null]"#, ["nil", "nil_text"]),
        ] {
            let f = Filter(vec![ListCondition::Compare {
                field: FieldPath(vec!["metadata".into(), "n".into()]),
                op: CompareOp::In,
                value: RawJson(Bytes::from(value.to_string())),
            }]);
            let hits = s.list(&f, None, Page::default()).await.unwrap().value.unwrap();
            let mut got: Vec<&str> = hits.iter().map(|r| r.id.id.0.as_ref()).collect();
            got.sort();
            assert_eq!(got, ids, "{value}");
        }
    }

    #[tokio::test]
    async fn a_null_member_is_present() {
        let s = scope().await;
        for (id, b) in [("nil", r#"{"v":null}"#), ("empty", r#"{"v":""}"#), ("none", "{}")] {
            s.put(ResourceId::head(Scope::This, Id(id.into())), body("t", b), Guards::default()).await.unwrap();
        }
        let field = || FieldPath(vec!["body".into(), "v".into()]);
        for (cond, ids) in [
            (ListCondition::Has { field: field() }, vec!["empty", "nil"]),
            (ListCondition::Missing { field: field() }, vec!["none"]),
        ] {
            let hits = s.list(&Filter(vec![cond.clone()]), None, Page::default()).await.unwrap().value.unwrap();
            let mut got: Vec<&str> = hits.iter().map(|r| r.id.id.0.as_ref()).collect();
            got.sort();
            assert_eq!(got, ids, "{cond:?}");
        }
    }

    #[tokio::test]
    async fn importing_over_a_retired_id_conflicts_that_record_and_loads_the_rest() {
        let s = scope().await;
        let t = |id: &str| ResourceId::head(Scope::This, Id(id.into()));
        for id in ["r1", "r2", "r3"] {
            s.put(t(id), body("issue", r#"{"v":"saved"}"#), Guards::default()).await.unwrap();
        }
        let export = s.export(&Filter::default(), None, false, Page::default()).await.unwrap().value.unwrap();
        s.delete(t("r2"), Guards::default()).await.unwrap();
        s.put(t("r3"), body("issue", r#"{"v":"later"}"#), Guards::default()).await.unwrap();

        let ack = s.import(&export, ImportStrategy::default()).await.unwrap().value.unwrap();
        assert!(matches!(ack.results[2], ImportResult::Conflicted { .. }), "{:?}", ack.results);
        assert_eq!(ack.accepted_through, Ordinal(5));
        assert_eq!((ack.tallies.imported, ack.tallies.conflicts.len()), (2, 1));
        assert!(matches!(s.get(&t("r2"), None).await, Err(BdpError::Erased { .. })));
        let r3 = s.get(&t("r3"), None).await.unwrap().value.unwrap();
        assert!(String::from_utf8_lossy(&r3.body.0).contains("saved"));
    }

    /// 0.2.3 guard: `ifAbsent` (`If-None-Match: *`) is create-if-absent, faulting with the SAME code
    /// as a create collision. It is put-only — patch/delete refuse it.
    #[tokio::test]
    async fn if_absent_guard_is_create_if_absent_and_put_only() {
        let s = scope().await;
        let t = || ResourceId::head(Scope::This, Id("ia".into()));
        s.put(t(), body("Task", r#"{"n":1}"#), Guards::if_absent()).await.unwrap();
        let got = s.put(t(), body("Task", r#"{"n":2}"#), Guards::if_absent()).await;
        assert!(matches!(got, Err(BdpError::IdentityTaken(_))), "got {got:?}");
        let p = JsonPatch(RawJson(Bytes::from(r#"[]"#.as_bytes().to_vec())));
        assert!(s.patch(t(), p, Guards::if_absent()).await.is_err(), "ifAbsent refused on patch");
        assert!(s.delete(t(), Guards::if_absent()).await.is_err(), "ifAbsent refused on delete");
    }

    /// 0.2.3 guard: `precondition` is a STATE guard in the same flat-AND `Filter` grammar `list`
    /// uses — and it is lowered through list's OWN `list_condition_sql`, so it cannot diverge from
    /// list semantics. A failed guard changes nothing.
    #[tokio::test]
    async fn precondition_state_guard_gates_the_write() {
        let s = scope().await;
        let t = || ResourceId::head(Scope::This, Id("pc".into()));
        s.put(t(), body("Task", r#"{"status":"open"}"#), Guards::default()).await.unwrap();
        let guard = |want: &str| Guards {
            precondition: Some(Filter(vec![ListCondition::Compare {
                field: FieldPath(vec!["body".into(), "status".into()]),
                op: CompareOp::Eq,
                value: RawJson(Bytes::from(format!("\"{want}\""))),
            }])),
            ..Default::default()
        };
        s.put(t(), body("Task", r#"{"status":"closed"}"#), guard("open")).await.unwrap();
        let got = s.put(t(), body("Task", r#"{"status":"reopened"}"#), guard("open")).await;
        assert!(matches!(got, Err(BdpError::PreconditionFailed { .. })), "got {got:?}");
        let now = s.get(&t(), None).await.unwrap().value.unwrap();
        assert!(String::from_utf8_lossy(&now.body.0).contains("closed"), "no change on a failed guard");
    }

    /// A relationship RESOURCE: its body carries the structural source/target pair, which is the
    /// only thing that distinguishes a relationship (core.lumen §rel).
    fn rel(kind: &str, source: &str, target: &str) -> CreateBody {
        CreateBody {
            authority: Some(ResourceId::head(Scope::Named(ScopeName("types".into())), Id(kind.into()))),
            r#type: Kind(kind.into()),
            body: RawJson(Bytes::from(format!(
                r#"{{"source":{{"id":"{source}"}},"target":{{"id":"{target}"}}}}"#
            ))),
            metadata: None,
        }
    }

    /// 0.2.3 REL-AS-RESOURCE — the gap the 0.2.2 profiler masked. A relationship resource must
    /// contribute ONE adjacency row whose tail is its `source` and whose head is its `target`, so
    /// `walk`'s single-hop pivot is the relationship step. Derived as holder refs it instead
    /// produced dep->source and dep->target, and A->B needed a two-hop join.
    ///
    /// Also pins that the relationship TYPE is the traversal family, so one relationship type does
    /// not leak into a walk scoped to another between the same endpoints.
    #[tokio::test]
    async fn relationship_resource_yields_source_to_target_adjacency() {
        let s = scope().await;
        // A blocks-chain A -> B -> C, each hop its own relationship resource, plus an unrelated
        // relationship type out of the same source.
        for (eid, kind, src, tgt) in [
            ("e1", "issue/blocks", "A", "B"),
            ("e2", "issue/blocks", "B", "C"),
            ("e3", "issue/relates", "A", "Z"),
        ] {
            s.put(
                ResourceId::head(Scope::This, Id(eid.into())),
                rel(kind, src, tgt),
                Guards::default(),
            )
            .await
            .unwrap();
        }

        // the adjacency's tail is the SOURCE, not the relationship resource
        let from_a = s.edges_from("A").await.unwrap();
        assert!(
            from_a.iter().any(|(fp, to, fam)| fp == REL_FROMPROP && to == "B" && fam == "issue/blocks"),
            "A should have a source->target row to B; got {from_a:?}"
        );
        assert!(s.edges_from("e1").await.unwrap().is_empty(), "the edge resource itself is not a tail");

        // one hop of `blocks` from A reaches B; the closure reaches C
        let a = ResourceId::head(Scope::This, Id("A".into()));
        let one = s.walk(&a, None, Some("issue/blocks"), Direction::Forward, Some(1)).await.unwrap();
        assert_eq!(sorted_ids(one), vec!["B"], "single hop is the relationship step");
        let all = s.walk(&a, None, Some("issue/blocks"), Direction::Forward, None).await.unwrap();
        assert_eq!(sorted_ids(all), vec!["B", "C"], "closure follows source->target transitively");
        // the family scopes the walk — `relates` does not leak in
        let rel_only = s.walk(&a, None, Some("issue/relates"), Direction::Forward, None).await.unwrap();
        assert_eq!(sorted_ids(rel_only), vec!["Z"]);
        // reverse pivots target->source
        let c = ResourceId::head(Scope::This, Id("C".into()));
        let back = s.walk(&c, None, Some("issue/blocks"), Direction::Reverse, None).await.unwrap();
        assert_eq!(sorted_ids(back), vec!["A", "B"], "reverse closure");
    }

    /// Retiring a STRUCTURAL endpoint cascades to the relationship bound to it — core.lumen §rel:
    /// "a relationship never outlives a structural endpoint". Retiring the relationship itself drops
    /// only its own row and leaves its endpoints alone.
    #[tokio::test]
    async fn retiring_a_structural_endpoint_cascades_to_the_relationship() {
        let s = scope().await;
        // The endpoints must EXIST to be retired. This test used to delete a `B` that had never been
        // created, and passed only because a delete of a never-created id wrongly minted a tombstone
        // and ran the cascade — asserting the cascade via a path a real store never takes. You cannot
        // retire what was never admitted.
        for e in ["A", "B"] {
            s.put(ResourceId::head(Scope::This, Id(e.into())), body("issue", "{}"), Guards::default())
                .await
                .unwrap();
        }
        s.put(ResourceId::head(Scope::This, Id("e1".into())), rel("issue/blocks", "A", "B"), Guards::default())
            .await
            .unwrap();
        assert_eq!(s.edges_from("A").await.unwrap().len(), 1);
        // retire the TARGET endpoint: the relationship cannot outlive it
        s.delete(ResourceId::head(Scope::This, Id("B".into())), Guards::default()).await.unwrap();
        assert!(s.edges_from("A").await.unwrap().is_empty(), "endpoint retirement cascaded");

        // and retiring the relationship resource itself drops just its row
        let s2 = scope().await;
        for e in ["P", "Q"] {
            s2.put(ResourceId::head(Scope::This, Id(e.into())), body("issue", "{}"), Guards::default())
                .await
                .unwrap();
        }
        s2.put(ResourceId::head(Scope::This, Id("e9".into())), rel("issue/blocks", "P", "Q"), Guards::default())
            .await
            .unwrap();
        assert_eq!(s2.edges_from("P").await.unwrap().len(), 1);
        s2.delete(ResourceId::head(Scope::This, Id("e9".into())), Guards::default()).await.unwrap();
        assert!(s2.edges_from("P").await.unwrap().is_empty(), "the relationship's own row is gone");
    }

    /// 0.2.3: patch is ROOT-ADDRESSED, so `/type` is mutable through it — the only way it moves.
    #[tokio::test]
    async fn patch_can_retype_through_root_addressing() {
        let s = scope().await;
        let t = || ResourceId::head(Scope::This, Id("rt".into()));
        s.put(t(), body("Task", "{}"), Guards::default()).await.unwrap();
        let patch = JsonPatch(RawJson(Bytes::from(
            r#"[{"op":"replace","path":"/type","value":"issue/bug"}]"#.as_bytes().to_vec(),
        )));
        s.patch(t(), patch, Guards::default()).await.unwrap();
        let got = s.get(&t(), None).await.unwrap().value.unwrap();
        assert_eq!(got.r#type.0.as_ref(), "issue/bug", "/type is patchable");
    }

    #[tokio::test]
    async fn delete_then_erased() {
        let s = scope().await;
        let id = Id("d1".into());
        s.put(ResourceId::head(Scope::This, id.clone()), body("Task", "{}"), Guards::default()).await.unwrap();
        s.delete(ResourceId::head(Scope::This, id.clone()), Guards::default()).await.unwrap();
        let got = s.get(&ResourceId::head(Scope::This, id.clone()), None).await;
        assert!(matches!(got, Err(BdpError::Erased { .. })), "got {got:?}");
    }

    #[tokio::test]
    async fn resolve_batch_present_absent_erased() {
        let s = scope().await;
        let present = Id("r-present".into());
        let erased = Id("r-erased".into());
        s.put(ResourceId::head(Scope::This, present.clone()), body("Task", r#"{"status":"open"}"#), Guards::default()).await.unwrap();
        s.put(ResourceId::head(Scope::This, erased.clone()), body("Task", "{}"), Guards::default()).await.unwrap();
        s.delete(ResourceId::head(Scope::This, erased.clone()), Guards::default()).await.unwrap();
        // order is preserved; a never-created id resolves Absent (not an error)
        let refs = vec![
            ResourceId::head(Scope::This, present.clone()),
            ResourceId::head(Scope::This, Id("r-missing".into())),
            ResourceId::head(Scope::This, erased.clone()),
        ];
        let v = s.resolve(&refs, None).await.unwrap().value.unwrap();
        assert_eq!(v.len(), 3);
        assert!(matches!(v[0], ResolvedResource::Present(Resource { .. })), "present; got {:?}", v[0]);
        assert!(matches!(v[1], ResolvedResource::Absent), "absent; got {:?}", v[1]);
        assert!(matches!(v[2], ResolvedResource::Erased(_)), "erased; got {:?}", v[2]);
    }

    #[tokio::test]
    async fn apply_is_atomic() {
        let s = scope().await;
        let good = Id("a-good".into());
        let dup = Id("a-dup".into());
        // pre-create the id the second write will collide on
        s.put(ResourceId::head(Scope::This, dup.clone()), body("Task", "{}"), Guards::default()).await.unwrap();
        // a write-set whose SECOND write fails (create of an existing id) must leave the first unwritten
        let writes = vec![
            Write::Put { target: ResourceId::head(Scope::This, good.clone()), body: body("Task", "{}"), guards: Guards::default() },
            Write::Create { requested: Some(RequestedId::Exact(dup.clone())), body: body("Task", "{}") },
        ];
        let r = s.apply(&writes).await;
        assert!(r.is_err(), "apply should fail on the duplicate create");
        let got = s.get(&ResourceId::head(Scope::This, good.clone()), None).await;
        assert!(matches!(got, Err(BdpError::NotFound(_))), "rolled back; got {got:?}");
    }

    #[tokio::test]
    async fn patch_applies_delta_bumps_rev_keeps_kind() {
        let s = scope().await;
        let id = Id("p1".into());
        let r0 = s.put(ResourceId::head(Scope::This, id.clone()), body("Task", r#"{"status":"open","n":1}"#), Guards::default()).await.unwrap().value.unwrap();
        let rev0 = r0.rev.clone().unwrap();
        let patch = JsonPatch(RawJson(Bytes::from(
            r#"[{"op":"replace","path":"/body/status","value":"closed"},{"op":"add","path":"/body/assignee","value":"ada"}]"#.as_bytes().to_vec(),
        )));
        let r1 = s.patch(ResourceId::head(Scope::This, id.clone()), patch, Guards::default()).await.unwrap().value.unwrap();
        assert_ne!(r1.rev.unwrap().0.as_ref(), rev0.0.as_ref(), "patch mints a new rev");
        match s.get(&ResourceId::head(Scope::This, id.clone()), None).await.unwrap().value.unwrap() {
            Resource { r#type: kind, body: properties, .. } => {
                assert_eq!(kind.0.as_ref(), "Task", "kind carries over");
                let p = String::from_utf8_lossy(&properties.0);
                assert!(p.contains("closed") && p.contains("ada") && p.contains(r#""n""#), "delta applied, untouched field kept: {p}");
            }
        }
    }

    #[tokio::test]
    async fn patch_if_rev_guards() {
        let s = scope().await;
        let id = Id("p2".into());
        s.put(ResourceId::head(Scope::This, id.clone()), body("Task", r#"{"n":1}"#), Guards::default()).await.unwrap();
        let patch = JsonPatch(RawJson(Bytes::from(r#"[{"op":"replace","path":"/body/n","value":2}]"#.as_bytes().to_vec())));
        let r = s.patch(ResourceId::head(Scope::This, id.clone()), patch, Guards::if_revision(Rev("stale-rev".into()))).await;
        assert!(matches!(r, Err(BdpError::RevisionMismatch { .. })), "stale if_rev must be rejected; got {r:?}");
    }

    #[tokio::test]
    async fn export_import_roundtrip_set_current() {
        let a = scope().await;
        a.put(ResourceId::head(Scope::This, Id("x".into())), body("Task", r#"{"status":"open"}"#), Guards::default()).await.unwrap();
        a.put(ResourceId::head(Scope::This, Id("y".into())), body("Note", r#"{"text":"hi"}"#), Guards::default()).await.unwrap();

        // export current state: Begin · Record · Record · End(count=2)
        let exp = a.export(&Filter::default(), None, false, Page::default()).await.unwrap().value.unwrap();
        assert!(matches!(exp.first(), Some(ExportRecord::Begin(_))), "starts with Begin");
        assert!(matches!(exp.last(), Some(ExportRecord::End(ExportEnd { count })) if *count == 2), "ends with End(2)");
        assert_eq!(exp.iter().filter(|r| matches!(r, ExportRecord::Record(_))).count(), 2);

        // import into a FRESH scope and verify the round-trip
        let b = scope().await;
        let rep = b.import(&exp, ImportStrategy::default()).await.unwrap();
        assert!(!rep.not_implemented, "import is offered");
        let ack = rep.value.expect("an ack");
        assert!(ack.complete, "a one-shot import returns an already-complete ack");
        assert_eq!(ack.accepted_through, Ordinal(4));
        assert_eq!(ack.tallies.imported, 2);
        assert_eq!(ack.results.len(), 4, "one fate per offered record");
        assert_eq!(b.list(&Filter::default(), None, Page::default()).await.unwrap().value.unwrap().len(), 2, "both beads imported");
        match b.get(&ResourceId::head(Scope::This, Id("x".into())), None).await.unwrap().value.unwrap() {
            Resource { r#type: kind, body: properties, .. } => {
                assert_eq!(kind.0.as_ref(), "Task", "kind survived the round-trip");
                assert!(String::from_utf8_lossy(&properties.0).contains("open"), "properties survived");
            }
        }
    }

    #[tokio::test]
    async fn change_epoch_and_export_position_share_a_cut() {
        async fn cut(s: &PgScope) -> (String, u64, u64) {
            let (epoch, result) = s.export_with_epoch(&Filter::default(), None, false, Page::default()).await.unwrap();
            let records = result.value.unwrap();
            let Some(ExportRecord::Begin(begin)) = records.first() else { panic!("missing opener") };
            let Some(ExportRecord::End(end)) = records.last() else { panic!("missing end") };
            assert_eq!(records.len() as u64, end.count + 2);
            (epoch, begin.change_ordinal.unwrap(), end.count)
        }

        let mut s = scope().await;
        let mut other = scope().await;
        let conn = std::env::var("BDP_PG").unwrap_or_else(|_| CONN.into());
        let mut reopened = PgScope::connect(&conn, s.scope_name.clone()).await.unwrap();
        let (a, b) = tokio::join!(s.prepare_change_log(), reopened.prepare_change_log());
        a.unwrap();
        b.unwrap();
        other.prepare_change_log().await.unwrap();
        let (epoch, pos, count) = cut(&s).await;
        assert_eq!((pos, count), (0, 0));
        assert_ne!(epoch, cut(&other).await.0);
        assert_eq!(epoch, cut(&reopened).await.0);
        let id = ResourceId::head(Scope::This, Id("item".into()));
        for _ in 0..2 {
            s.put(id.clone(), body("Task", "{}"), Guards::default()).await.unwrap();
        }
        let (_, position, count) = cut(&s).await;
        assert_eq!(count, 1);
        assert!(position > count);
        let replacement = Uuid::new_v4().to_string();
        // An epoch and boundary published together must never be split across a cut.
        let tx = s.client.transaction().await.unwrap();
        tx.execute("update bdp_change_epochs set epoch=$2 where scope=$1",
            &[&s.scope_name, &replacement]).await.unwrap();
        let next: i64 = tx.query_one(
            "insert into bdp_call_frames(scope,transaction_id,fields) values ($1,'test','{}') returning ordinal",
            &[&s.scope_name]).await.unwrap().get(0);
        let before = (epoch, position, 1);
        let after = (replacement, next as u64, 1);
        assert_eq!(cut(&reopened).await, before);
        let (commit, observed) = tokio::join!(tx.commit(), cut(&reopened));
        commit.unwrap();
        assert!(observed == before || observed == after);
        assert_eq!(cut(&reopened).await, after);
        s.client.execute("delete from bdp_change_epochs where scope=$1", &[&s.scope_name]).await.unwrap();
        assert!(s.export_with_epoch(&Filter::default(), None, false, Page::default()).await.is_err());
        assert!(s.export(&Filter::default(), None, false, Page::default()).await.is_ok());
    }

    #[tokio::test]
    async fn export_revisions_includes_history() {
        let s = scope().await;
        let id = ResourceId::head(Scope::This, Id("h".into()));
        s.put(id.clone(), body("Task", r#"{"n":1}"#), Guards::default()).await.unwrap();
        s.put(id.clone(), body("Task", r#"{"n":2}"#), Guards::default()).await.unwrap();
        // current-state export: one record; revisions export: both revisions oldest-first
        let cur = s.export(&Filter::default(), None, false, Page::default()).await.unwrap().value.unwrap();
        assert_eq!(cur.iter().filter(|r| matches!(r, ExportRecord::Record(_))).count(), 1);
        let hist = s.export(&Filter::default(), None, true, Page::default()).await.unwrap().value.unwrap();
        let recs: Vec<_> = hist.iter().filter_map(|r| if let ExportRecord::Record(Resource { body: properties, .. }) = r { Some(String::from_utf8_lossy(&properties.0).into_owned()) } else { None }).collect();
        assert_eq!(recs.len(), 2, "both revisions exported");
        assert!(recs[0].contains("\"n\": 1") || recs[0].contains("\"n\":1"), "oldest first: {:?}", recs);
    }

    #[tokio::test]
    async fn revisions_walks_one_resources_chain_oldest_first() {
        let s = scope().await;
        let id = ResourceId::head(Scope::This, Id("rh".into()));
        s.put(id.clone(), body("Task", r#"{"n":1}"#), Guards::default()).await.unwrap();
        s.put(id.clone(), body("Task", r#"{"n":2}"#), Guards::default()).await.unwrap();
        s.put(id.clone(), body("Task", r#"{"n":3}"#), Guards::default()).await.unwrap();
        // A SECOND resource, so the query is shown to be id-scoped rather than scope-wide. Without
        // it a missing `and id=$2` would pass every assertion below on a single-resource store.
        s.put(
            ResourceId::head(Scope::This, Id("other".into())),
            body("Task", r#"{"n":99}"#),
            Guards::default(),
        )
        .await
        .unwrap();

        let hist = s.revisions(&id, None, Page::default()).await.unwrap().value.unwrap();
        let ns: Vec<String> = hist
            .iter()
            .map(|r| String::from_utf8_lossy(&r.body.0).into_owned())
            .collect();
        assert_eq!(ns.len(), 3, "three writes to this id, three revisions: {ns:?}");
        assert!(ns[0].contains("1"), "oldest first: {ns:?}");
        assert!(ns[2].contains("3"), "newest last: {ns:?}");
        assert!(!ns.iter().any(|b| b.contains("99")), "another id's history must not leak in: {ns:?}");

        // Paging pushed into SQL: limit takes the OLDEST, `from` is inclusive of its ordinal.
        let one = s
            .revisions(&id, None, Page { after: None, from: None, limit: Some(1) })
            .await
            .unwrap()
            .value
            .unwrap();
        assert_eq!(one.len(), 1);
        assert!(String::from_utf8_lossy(&one[0].body.0).contains("1"), "limit keeps the oldest");

        // A never-existing id is NotFound, NOT an empty history -- the two are one line apart in
        // the backend and nothing like each other to a caller.
        match s.revisions(&ResourceId::head(Scope::This, Id("nope".into())), None, Page::default()).await {
            Err(BdpError::NotFound(_)) => {}
            other => panic!("expected NotFound for an id that never existed; got {other:?}"),
        }

        // THE TOMBSTONE IS PART OF THE HISTORY as of rc2 (`a61a499e`) -- this asserted its absence
        // until the spec settled the other way.
        s.delete(id.clone(), Guards::default()).await.unwrap();
        let after_delete = s.revisions(&id, None, Page::default()).await.unwrap().value.unwrap();
        assert_eq!(after_delete.len(), 4, "three writes plus the tombstone revision");

        // ITS SHAPE, not just its presence: `retired: true` AND a null body. Either alone would
        // let a live revision with an empty body pass for a tombstone, or a tombstone pass for a
        // live resource -- which is the confusion `retired` was added to end.
        let tomb = after_delete.last().expect("the tombstone is last");
        assert_eq!(tomb.retired, Some(true), "the final revision is retired");
        assert_eq!(&*tomb.body.0, b"null", "a tombstone's body is null");
        assert!(after_delete[..3].iter().all(|r| r.retired.is_none()), "live revisions are not retired");

        // AND IT IS REACHABLE BY PINNING IT, which is the half that makes retirement observable
        // rather than merely an error. The unpinned read still faults 410.
        let pinned = ResourceId { scope: Scope::This, id: id.id.clone(), rev: tomb.id.rev.clone() };
        let got = s.get(&pinned, None).await.expect("a pinned tombstone read succeeds").value.unwrap();
        assert_eq!(got.retired, Some(true));
        match s.get(&id, None).await {
            Err(BdpError::Erased { at, .. }) => {
                assert_eq!(Some(at), tomb.id.rev.clone(), "the 410 names the revision now readable");
            }
            other => panic!("an unpinned read of a retired resource must fault 410; got {other:?}"),
        }

        // A SELECTOR IS REFUSED AT THE TRAIT, not only at the protocol boundary. The first cut
        // guarded this in the server only, so `direct` accepted and ignored while every protocol
        // subject refused — a transport-dependent guarantee (bdp-rs#5).
        match s.revisions(&id, Some(&Selector(RawJson(Bytes::from_static(b"{}")))), Page::default()).await {
            Err(BdpError::InvalidParameter { param, .. }) => assert_eq!(param, "select"),
            other => panic!("a selector must be refused, not ignored; got {other:?}"),
        }

        // And it advertises the family, because this scope is versioned.
        assert!(
            s.capabilities().iter().any(|c| matches!(c, PrimitiveCapabilities::Revisions(_))),
            "a versioned scope advertises Revisions"
        );
    }

    #[tokio::test]
    async fn istype_subtype_prefix_performs() {
        let s = scope().await;
        let n = 600usize;
        // half bead/issue/bug (⊑ bead/issue), half bead/task (not) — path-kinds
        let mut writes = Vec::with_capacity(n);
        for i in 0..n {
            let kind = if i % 2 == 0 { "bead/issue/bug" } else { "bead/task" };
            writes.push(Write::Put {
                target: ResourceId::head(Scope::This, Id(format!("k{i}").into())),
                body: body(kind, "{}"),
                guards: Guards::default(),
            });
        }
        s.apply(&writes).await.unwrap();

        // isType(bead/issue, exact:false) = the kind-path PREFIX → every bead/issue/* (indexed range scan)
        let sub = Filter(vec![ListCondition::IsType { r#type: TypeRef::bare("bead/issue"), r#match: TypeMatch::IsA }]);
        let t = std::time::Instant::now();
        let got = s.list(&sub, None, Page::default()).await.unwrap().value.unwrap();
        let dt = t.elapsed();
        assert_eq!(got.len(), n / 2, "subtype prefix matched every bead/issue/* and no bead/task");

        // exact:true on the leaf matches the leaves; exact:true on the interior path matches nothing stored
        let leaf = Filter(vec![ListCondition::IsType { r#type: TypeRef::bare("bead/issue/bug"), r#match: TypeMatch::Exact }]);
        assert_eq!(s.list(&leaf, None, Page::default()).await.unwrap().value.unwrap().len(), n / 2, "exact leaf");
        let interior = Filter(vec![ListCondition::IsType { r#type: TypeRef::bare("bead/issue"), r#match: TypeMatch::Exact }]);
        assert_eq!(s.list(&interior, None, Page::default()).await.unwrap().value.unwrap().len(), 0, "exact interior matches no stored bead");

        println!("isType subtype-prefix over {n} beads: {dt:?}");
        assert!(dt < std::time::Duration::from_millis(500), "indexed prefix scan should be quick; was {dt:?}");
    }

    #[tokio::test]
    async fn list_unadvertised_condition_is_limit_exceeded() {
        let s = scope().await;
        s.put(ResourceId::head(Scope::This, Id("a".into())), body("Task", r#"{"tags":["x"]}"#), Guards::default()).await.unwrap();
        // pg advertises Compare/Matches/Has/Missing/IsType — NOT Contains. A Contains condition is
        // within the advertised `list` op but exceeds its advertised condition set → over-limit
        // (400 `invalid-parameter` per ea2495c6 + ae703386), not not_implemented and not a generic
        // Unprocessable. `list` declares [400] and never 422, so the status this once answered was
        // one its own operation does not declare.
        let filter = Filter(vec![ListCondition::Contains {
            field: FieldPath(vec!["body".into(), "tags".into()]),
            value: RawJson(Bytes::from(b"\"x\"".to_vec())),
        }]);
        let r = s.list(&filter, None, Page::default()).await;
        match &r {
            Err(BdpError::InvalidParameter { param, .. }) => assert_eq!(param, "where"),
            other => panic!("unadvertised condition kind -> InvalidParameter; got {other:?}"),
        }
    }

    // --- graph capability: edge derivation + acyclicity on write ---

    /// A bead with a single `dependsOn` ref property.
    fn dep(to: &str) -> CreateBody {
        body("Task", &format!(r#"{{"dependsOn":{{"id":"{to}"}}}}"#))
    }

    #[tokio::test]
    async fn edges_derived_from_ref_property() {
        let s = scope().await;
        s.put(ResourceId::head(Scope::This, Id("A".into())), dep("B"), Guards::default()).await.unwrap();
        let edges = s.edges_from("A").await.unwrap();
        assert_eq!(edges, vec![("dependsOn".to_string(), "B".to_string(), "dependsOn".to_string())]);
    }

    #[tokio::test]
    async fn local_walk_never_follows_a_foreign_or_uri_decoy() {
        let s = scope().await;
        let id = |key: &str| ResourceId::head(Scope::This, Id(key.to_owned().into()));
        s.put(id("B"), dep("C"), Guards::default()).await.unwrap();
        for (key, scope) in [("foreign", "https://remote.invalid/"), ("absolute", "uri")] {
            let doc = serde_json::json!({"dependsOn":{"scope":scope,"id":"B","rev":"r3"}});
            s.put(id(key), body("Task", &doc.to_string()), Guards::default()).await.unwrap();
            assert!(s.walk(&id(key), Some("dependsOn"), None, Direction::Forward, None).await.unwrap().is_empty());
            for (source, target) in [
                (serde_json::json!({"id":"B"}), doc["dependsOn"].clone()),
                (doc["dependsOn"].clone(), serde_json::json!({"id":"B"})),
            ] {
                let endpoints = serde_json::json!({"source":source,"target":target});
                s.put(id("link"), body("rel/link", &endpoints.to_string()), Guards::default()).await.unwrap();
            }
        }
        assert!(s.walk(&id("B"), Some("dependsOn"), None, Direction::Reverse, None).await.unwrap().is_empty());
        assert_eq!(s.edges_from("B").await.unwrap().len(), 1);
    }

    #[tokio::test]
    async fn retyping_replaces_only_rows_owned_by_the_edited_resource() {
        let s = scope().await;
        let id = |key: &str| ResourceId::head(Scope::This, Id(key.to_owned().into()));
        let link = |from: &str, to: &str| body("rel/link", &serde_json::json!({
            "source":{"id":from},"target":{"id":to}
        }).to_string());
        s.put(id("incident"), link("owner","other"), Guards::default()).await.unwrap();
        s.put(id("owner"), dep("B"), Guards::default()).await.unwrap();
        assert_eq!(s.edges_from("owner").await.unwrap().len(), 2);
        s.put(id("owner"), link("X","Y"), Guards::default()).await.unwrap();
        assert_eq!(s.edges_from("owner").await.unwrap()[0].1, "other");
        assert_eq!(s.edges_from("owner").await.unwrap().len(), 1);
        assert_eq!(s.edges_from("X").await.unwrap()[0].1, "Y");
        s.put(id("owner"), body("Task", "{}"), Guards::default()).await.unwrap();
        assert!(s.edges_from("X").await.unwrap().is_empty());
        assert_eq!(s.edges_from("owner").await.unwrap().len(), 1);
    }

    #[tokio::test]
    async fn self_loop_rejected() {
        let s = scope().await;
        let r = s.put(ResourceId::head(Scope::This, Id("X".into())), dep("X"), Guards::default()).await;
        assert!(matches!(r, Err(BdpError::Conflict(ConstraintViolation::Cycle { .. }))), "got {r:?}");
        // the write rolled back: X was never committed
        let got = s.get(&ResourceId::head(Scope::This, Id("X".into())), None).await;
        assert!(matches!(got, Err(BdpError::NotFound(_))), "got {got:?}");
    }

    #[tokio::test]
    async fn cycle_rejected_and_rolled_back() {
        let s = scope().await;
        s.put(ResourceId::head(Scope::This, Id("A".into())), dep("B"), Guards::default()).await.unwrap();
        s.put(ResourceId::head(Scope::This, Id("B".into())), dep("C"), Guards::default()).await.unwrap();
        s.put(ResourceId::head(Scope::This, Id("C".into())), body("Task", "{}"), Guards::default()).await.unwrap();
        // C -> A would close A -> B -> C -> A
        let r = s.put(ResourceId::head(Scope::This, Id("C".into())), dep("A"), Guards::default()).await;
        assert!(matches!(r, Err(BdpError::Conflict(ConstraintViolation::Cycle { .. }))), "got {r:?}");
        // C's failed write rolled back: no edge from C
        assert!(s.edges_from("C").await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn acyclicity_cost_on_a_long_chain() {
        let s = scope().await;
        let n = 200usize;
        for i in 0..n {
            s.put(ResourceId::head(Scope::This, Id(format!("n{i}").into())), dep(&format!("n{}", i + 1)), Guards::default())
                .await
                .unwrap();
        }
        s.put(ResourceId::head(Scope::This, Id(format!("n{n}").into())), body("Task", "{}"), Guards::default()).await.unwrap();
        // close the loop: n{n} -> n0 makes the whole chain cyclic
        let t = std::time::Instant::now();
        let r = s.put(ResourceId::head(Scope::This, Id(format!("n{n}").into())), dep("n0"), Guards::default()).await;
        let elapsed = t.elapsed();
        assert!(matches!(r, Err(BdpError::Conflict(ConstraintViolation::Cycle { .. }))), "got {r:?}");
        println!("acyclicity: a back-edge over a {n}-deep chain was rejected in {elapsed:?}");
    }

    // --- list: flat-filter discovery over current state ---

    #[tokio::test]
    async fn list_empty_and_compare() {
        let s = scope().await;
        s.put(ResourceId::head(Scope::This, Id("a".into())), body("Task", r#"{"status":"open"}"#), Guards::default()).await.unwrap();
        s.put(ResourceId::head(Scope::This, Id("b".into())), body("Task", r#"{"status":"closed"}"#), Guards::default()).await.unwrap();
        s.put(ResourceId::head(Scope::This, Id("c".into())), body("Task", r#"{"status":"open"}"#), Guards::default()).await.unwrap();
        // empty filter -> all current
        let all = s.list(&Filter::default(), None, Page::default()).await.unwrap().value.unwrap();
        assert_eq!(all.len(), 3);
        // `r.id.rev` — the item is a `Resource` and its identity is nested. Same assertion: a
        // versioned scope pins what it lists, so a caller can re-read the exact revision it saw.
        assert!(
            all.iter().all(|r| r.id.rev.is_some()),
            "list returns pinned representations"
        );
        // status == "open" -> a, c (ordered by id)
        let f = Filter(vec![ListCondition::Compare {
            field: FieldPath(vec!["body".into(), "status".into()]),
            op: CompareOp::Eq,
            value: RawJson(Bytes::from(r#""open""#.to_string())),
        }]);
        let open: Vec<String> = s.list(&f, None, Page::default()).await.unwrap().value.unwrap()
            .iter().map(|r| r.id.id.0.to_string()).collect();
        assert_eq!(open, vec!["a".to_string(), "c".to_string()]);
    }

    #[tokio::test]
    async fn list_has_missing_type_limit() {
        let s = scope().await;
        s.put(ResourceId::head(Scope::This, Id("x".into())), body("Task", r#"{"assignee":"kai"}"#), Guards::default()).await.unwrap();
        s.put(ResourceId::head(Scope::This, Id("y".into())), body("Bug", "{}"), Guards::default()).await.unwrap();
        let ids = |v: Vec<Resource>| v.iter().map(|r| r.id.id.0.to_string()).collect::<Vec<_>>();
        let has = Filter(vec![ListCondition::Has { field: FieldPath(vec!["body".into(), "assignee".into()]) }]);
        assert_eq!(ids(s.list(&has, None, Page::default()).await.unwrap().value.unwrap()), vec!["x".to_string()]);
        let missing = Filter(vec![ListCondition::Missing { field: FieldPath(vec!["body".into(), "assignee".into()]) }]);
        assert_eq!(ids(s.list(&missing, None, Page::default()).await.unwrap().value.unwrap()), vec!["y".to_string()]);
        let is_bug = Filter(vec![ListCondition::IsType { r#type: TypeRef::bare("Bug"), r#match: TypeMatch::IsA }]);
        assert_eq!(ids(s.list(&is_bug, None, Page::default()).await.unwrap().value.unwrap()), vec!["y".to_string()]);
        let limited = s.list(&Filter::default(), None, Page { limit: Some(1), ..Default::default() }).await.unwrap().value.unwrap();
        assert_eq!(limited.len(), 1);
    }

    // --- walk: edges-backed traversal (forward/reverse/transitive) ---

    fn sorted_ids(mut v: Vec<ResourceId>) -> Vec<String> {
        v.sort_by(|a, b| a.id.0.cmp(&b.id.0));
        v.iter().map(|r| r.id.0.to_string()).collect()
    }

    #[tokio::test]
    async fn walk_forward_reverse_and_depth() {
        let s = scope().await;
        // chain a -> b -> c -> d (each dependsOn the next)
        for (id, to) in [("a", "b"), ("b", "c"), ("c", "d")] {
            s.put(ResourceId::head(Scope::This, Id(id.into())), dep(to), Guards::default()).await.unwrap();
        }
        s.put(ResourceId::head(Scope::This, Id("d".into())), body("Task", "{}"), Guards::default()).await.unwrap();
        let a = ResourceId::head(Scope::This, Id("a".into()));
        let d = ResourceId::head(Scope::This, Id("d".into()));
        // forward transitive closure from a -> b, c, d
        let f = s.walk(&a, Some("dependsOn"), None, Direction::Forward, None).await.unwrap();
        assert_eq!(sorted_ids(f), vec!["b", "c", "d"]);
        // forward depth 1 from a -> b only
        let f1 = s.walk(&a, Some("dependsOn"), None, Direction::Forward, Some(1)).await.unwrap();
        assert_eq!(sorted_ids(f1), vec!["b"]);
        // reverse from d (what leads to d) -> a, b, c
        let r = s.walk(&d, Some("dependsOn"), None, Direction::Reverse, None).await.unwrap();
        assert_eq!(sorted_ids(r), vec!["a", "b", "c"]);
    }

    /// The regression guard for the 0.2.2 closure finding. A CHAIN cannot reproduce it: the blowup
    /// needs a DAG where a node is reachable by many distinct paths, so this seeds the profiler's
    /// shape — a backbone plus forward cross-links i->i+1, i+2, i+7.
    ///
    /// Baseline with the recursive CTE (no global visited set): 1200 nodes materialized 615,603
    /// recursive rows / 2.5M buffers in ~1.2s, and N=2400 ran past 100s. With the breadth-first
    /// closure each node is expanded at most once, so it should be roughly linear in N.
    ///
    /// Ignored by default (it seeds thousands of rows); run with
    /// `BDP_PG_N=2400 cargo test -p bdp-postgres -- --ignored --nocapture closure_scaling`.
    #[tokio::test]
    #[ignore = "perf measurement; seeds a large DAG"]
    async fn closure_scaling_on_a_dense_dag() {
        let s = scope().await;
        let n: usize = std::env::var("BDP_PG_N").ok().and_then(|v| v.parse().ok()).unwrap_or(1200);
        let seed = std::time::Instant::now();
        for i in 0..n {
            let targets: Vec<String> = [1usize, 2, 7]
                .iter()
                .map(|d| i + d)
                .filter(|j| *j < n)
                .map(|j| format!(r#"{{"id":"n{j}"}}"#))
                .collect();
            let props = format!(r#"{{"blocks":[{}]}}"#, targets.join(","));
            let b = CreateBody {
                authority: Some(ResourceId::head(Scope::Named(ScopeName("types".into())), Id("issue".into()))),
                r#type: Kind("issue/task".into()),
                body: RawJson(Bytes::from(props)),
                metadata: None,
            };
            s.put(ResourceId::head(Scope::This, Id(format!("n{i}").into())), b, Guards::default())
                .await
                .unwrap();
        }
        let seeded = seed.elapsed();
        let t = std::time::Instant::now();
        let reached = s
            .walk(&ResourceId::head(Scope::This, Id("n0".into())), Some("blocks"), None, Direction::Forward, None)
            .await
            .unwrap();
        let elapsed = t.elapsed();
        println!("closure: N={n} seeded in {seeded:?}; unbounded forward closure = {} nodes in {elapsed:?}", reached.len());
        assert_eq!(reached.len(), n - 1, "every node but the seed is reachable");
    }

    #[tokio::test]
    async fn walk_cost_on_a_long_chain() {
        let s = scope().await;
        let n = 500usize;
        for i in 0..n {
            s.put(ResourceId::head(Scope::This, Id(format!("n{i}").into())), dep(&format!("n{}", i + 1)), Guards::default())
                .await
                .unwrap();
        }
        s.put(ResourceId::head(Scope::This, Id(format!("n{n}").into())), body("Task", "{}"), Guards::default()).await.unwrap();
        let t = std::time::Instant::now();
        let reached = s
            .walk(&ResourceId::head(Scope::This, Id("n0".into())), Some("dependsOn"), None, Direction::Forward, None)
            .await
            .unwrap();
        let elapsed = t.elapsed();
        assert_eq!(reached.len(), n, "closure over a {n}-deep chain reaches n1..n{n}");
        println!("walk: forward transitive closure over a {n}-deep chain = {} nodes in {elapsed:?}", reached.len());
    }

    // --- changes: the changefeed (the append-log tailed by a cursor) ---

    #[tokio::test]
    async fn changes_reads_the_append_log() {
        let s = scope().await;
        s.put(ResourceId::head(Scope::This, Id("x".into())), body("Task", r#"{"n":1}"#), Guards::default()).await.unwrap(); // create
        s.put(ResourceId::head(Scope::This, Id("x".into())), body("Task", r#"{"n":2}"#), Guards::default()).await.unwrap(); // update
        s.put(ResourceId::head(Scope::This, Id("y".into())), body("Task", "{}"), Guards::default()).await.unwrap(); // create
        s.delete(ResourceId::head(Scope::This, Id("y".into())), Guards::default()).await.unwrap(); // delete

        let res = s.changes(Page::default(), None, None).await.unwrap();
        let events = res.value.unwrap();
        assert_eq!(events.len(), 4);
        let ops: Vec<ChangeOp> = events.iter().map(|e| e.op).collect();
        assert_eq!(ops, vec![ChangeOp::Create, ChangeOp::Update, ChangeOp::Create, ChangeOp::Delete]);
        // create carries a full post-image; delete carries top-level provenance, no body
        assert!(matches!(events[0].content, Some(ChangeContent::Full { .. })));
        let del = events.last().unwrap();
        assert!(del.content.is_none() && del.provenance.is_some());
        // cursor + head, and resuming after the cursor yields nothing new
        assert!(res.protocol.cursor.is_some() && res.protocol.head == Some(true));
        let resumed = s.changes(Page { after: res.protocol.cursor.clone(), ..Default::default() }, None, None).await.unwrap();
        assert!(resumed.value.unwrap().is_empty());
    }
}

#[cfg(test)]
mod ts_tests {
    use super::rfc3339;

    #[test]
    fn postgres_timestamps_are_normalized_to_rfc3339() {
        // What postgres actually hands back for a timestamptz.
        assert_eq!(rfc3339("2026-11-23 17:17:01.352115+00"), "2026-11-23T17:17:01.352115Z");
        assert_eq!(rfc3339("2026-11-23 17:17:01+00"), "2026-11-23T17:17:01Z");
        // A non-UTC offset keeps its sign and gains the minutes RFC 3339 requires.
        assert_eq!(rfc3339("2026-11-23 12:17:01-05"), "2026-11-23T12:17:01-05:00");
        assert_eq!(rfc3339("2026-11-23 12:17:01+05:30"), "2026-11-23T12:17:01+05:30");
        // No offset: the column is UTC, so make it explicit rather than leaving it floating.
        assert_eq!(rfc3339("2026-11-23 17:17:01"), "2026-11-23T17:17:01Z");
        // Already conformant, and the empty case, both pass through untouched.
        assert_eq!(rfc3339("2026-11-23T17:17:01Z"), "2026-11-23T17:17:01Z");
        assert_eq!(rfc3339(""), "");
    }
}
