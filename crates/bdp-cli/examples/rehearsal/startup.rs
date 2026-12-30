//! Disposable test store provisioning, never used by ordinary serve.
use super::{
    evidence,
    service::local::{Observer, listen},
};
use bdp_postgres::PgScope;
use bdp_protocol::rc811::{VERSION, catalog::leaf::Installation};

pub(super) async fn serve(
    scope: &str,
    mount: &str,
    port: u16,
    catalog: Option<Installation>,
    initialize: bool,
    graph_writes: bool,
    trace_calls: bool,
    proof: Option<std::path::PathBuf>,
) -> anyhow::Result<()> {
    let mount = match mount {
        "/" => "",
        "/v-bdp/" | "/v-bdp" => "/v-bdp",
        _ => anyhow::bail!("expected / or /v-bdp/"),
    };
    anyhow::ensure!(scope == "rust:pg", "expected --remote rust:pg");
    let socket = std::env::var("BDP_PG_SOCKET")?;
    anyhow::ensure!(
        socket.starts_with('/')
            && socket
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"/._-".contains(&c)),
        "expected absolute local socket directory"
    );
    let evidence = proof.as_deref().map(evidence::Sink::create).transpose()?;
    let mut store = PgScope::connect(
        &format!("host={socket} dbname=postgres user=tester"),
        if catalog.is_some() {
            "rc811-bound"
        } else {
            "rc811-local"
        },
    )
    .await
    .map_err(|e| anyhow::anyhow!("{e:?}"))?;
    if let Some(c) = &catalog {
        if trace_calls {
            store = store.with_trace();
        }
        store = bdp_cli::workspace::open::admit(store, c, initialize).await?;
    } else {
        store
            .prepare_change_log()
            .await
            .map_err(|e| anyhow::anyhow!("{e:?}"))?;
        store
            .journal()
            .await
            .map_err(|e| anyhow::anyhow!("{e:?}"))?;
    }
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", port)).await?;
    let base = format!("http://{}{mount}", listener.local_addr()?);
    let positions = store
        .page_positions(&base, VERSION)
        .await
        .map_err(|e| anyhow::anyhow!("{e:?}"))?;
    listen(
        store,
        listener,
        base,
        mount,
        positions,
        catalog,
        graph_writes,
        trace_calls,
        evidence.map(|s| Box::new(s) as Box<dyn Observer>),
    )
    .await
}
