//! `bdp-serve` — the postgres playtest server. Stands the `bdp-protocol` HTTP `Server` over a
//! `bdp-postgres` `PgScope` and self-migrates the database on start, so the lane is runnable with
//! one command against a plain postgres. A `RemoteScope` client (or the `lumen` CLI's remote
//! backend, once wired) drives it end-to-end.
//!
//! HTTP surface is the `bdp-protocol` spike: create / get / put / patch / delete / apply /
//! capabilities(discovery) / resolve-alias / revisions. `list` and `changes` are NOT mapped in
//! the spike — a client needing those drives the pg backend directly. See the crate NOTES.
//!
//! Configuration (all optional, env-overridable):
//!   BDP_SERVE_CONN   postgres connection string
//!                    (default: host=localhost port=5433 dbname=bdp user=postgres password=bdp)
//!   BDP_SERVE_BIND   listen address (default: 127.0.0.1:8787)
//!   BDP_SERVE_SCOPE  scope name this server root binds (default: bdp)

use bdp_postgres::PgScope;
use bdp_protocol::Server;

const DEFAULT_CONN: &str = "host=localhost port=5433 dbname=bdp user=postgres password=bdp";
const DEFAULT_BIND: &str = "127.0.0.1:8787";
const DEFAULT_SCOPE: &str = "bdp";

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let conn = std::env::var("BDP_SERVE_CONN").unwrap_or_else(|_| DEFAULT_CONN.to_string());
    let bind = std::env::var("BDP_SERVE_BIND").unwrap_or_else(|_| DEFAULT_BIND.to_string());
    let scope = std::env::var("BDP_SERVE_SCOPE").unwrap_or_else(|_| DEFAULT_SCOPE.to_string());

    let pg = PgScope::connect(&conn, scope.clone())
        .await
        .map_err(|e| format!("connect to postgres ({conn}): {e:?}"))?;
    pg.migrate()
        .await
        .map_err(|e| format!("apply migrations: {e:?}"))?;

    let listener = tokio::net::TcpListener::bind(&bind).await?;
    let addr = listener.local_addr()?;
    let server = Server::new(pg).with_public_base(format!("http://{addr}"));

    eprintln!("bdp-serve: scope={scope:?} listening on http://{addr} (pg: {conn})");
    eprintln!("bdp-serve: ready");
    server.serve(listener).await?;
    Ok(())
}
