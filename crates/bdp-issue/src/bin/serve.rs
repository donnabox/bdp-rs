//! `bdp-issue-serve` — stand up an in-memory Issue backend on an HTTP port for play-testing with
//! the `bd` CLI. Prints `listening on 127.0.0.1:<port>` once ready.
//!
//! Usage: `bdp-issue-serve [--port <p>] [--scope <name>]`  (port 0 = OS-assigned, printed).

use bdp_inmem::InMemScope;
use bdp_issue::IssueServer;

#[tokio::main(flavor = "current_thread")]
async fn main() -> std::io::Result<()> {
    let mut port: u16 = 7777;
    let mut scope_name = "inmem".to_string();
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        match a.as_str() {
            "--port" => port = args.next().and_then(|s| s.parse().ok()).unwrap_or(port),
            "--scope" => scope_name = args.next().unwrap_or(scope_name),
            "-h" | "--help" => {
                eprintln!("bdp-issue-serve [--port <p>] [--scope <name>]");
                return Ok(());
            }
            other => eprintln!("ignoring unknown arg: {other}"),
        }
    }

    let listener = tokio::net::TcpListener::bind(("127.0.0.1", port)).await?;
    let actual = listener.local_addr()?;
    let base = format!("http://{actual}");
    println!("listening on {actual}");
    eprintln!("bdp-issue reference backend — scope '{scope_name}', base {base}");

    let server = IssueServer::named(InMemScope::new(&scope_name), base, &scope_name);
    server.serve(listener).await
}
