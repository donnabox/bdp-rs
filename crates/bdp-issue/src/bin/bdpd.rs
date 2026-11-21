//! `bdpd` — the BDP **service** binary (bdp-cli.md §9). One uniform `serve` verb runs a backend
//! behind the BDP HTTP surface; the backend is SELECTED (`--backend`), not a distinct binary per
//! backend. The client (`bdp`) stays purely a client. Replaces the ad-hoc `bdp-issue-serve`.
//!
//! ```text
//! bdpd serve --backend <inmem|postgres|fs> [--port P] [--scope NAME|URI] [--default-type PATH] [--no-default-type]
//! ```
//!
//! First cut: only `--backend inmem` is wired (the Ephemeral reference scope). `postgres`/`fs` are
//! recognized but not yet mounted here — they return a clear not-wired message (deferred, per the
//! "first-cut shape, for design" note in §9).

use bdp_inmem::InMemScope;
use bdp_issue::IssueServer;

#[tokio::main(flavor = "current_thread")]
async fn main() -> std::io::Result<()> {
    let mut args = std::env::args().skip(1);
    match args.next().as_deref() {
        Some("serve") => {}
        Some("-h") | Some("--help") | None => {
            eprintln!("usage: bdpd serve --backend <inmem|postgres|fs> [--port P] [--scope NAME|URI] [--default-type PATH] [--no-default-type]");
            return Ok(());
        }
        Some(other) => {
            eprintln!("bdpd: unknown verb '{other}' (only `serve` so far)");
            std::process::exit(2);
        }
    }

    let mut backend = "inmem".to_string();
    let mut port: u16 = 8787;
    let mut scope_name = "inmem".to_string();
    // deployment create-default (a scope fact, never a pack hint) — matches `bdp-issue-serve`.
    let mut default_type = Some("issue/task".to_string());
    while let Some(a) = args.next() {
        match a.as_str() {
            "--backend" => backend = args.next().unwrap_or(backend),
            "--port" => port = args.next().and_then(|s| s.parse().ok()).unwrap_or(port),
            "--scope" => scope_name = args.next().unwrap_or(scope_name),
            "--default-type" => default_type = args.next().filter(|s| !s.is_empty()),
            "--no-default-type" => default_type = None,
            "-h" | "--help" => {
                eprintln!("bdpd serve --backend <inmem|postgres|fs> [--port P] [--scope NAME|URI] [--default-type PATH] [--no-default-type]");
                return Ok(());
            }
            other => eprintln!("bdpd: ignoring unknown arg '{other}'"),
        }
    }

    if backend != "inmem" {
        eprintln!("bdpd: backend '{backend}' is not yet wired into the aggregator (only `inmem` in this first cut)");
        std::process::exit(2);
    }

    let base = format!("http://127.0.0.1:{port}");
    let mut server = IssueServer::named(InMemScope::new(&scope_name), base.clone(), &scope_name);
    if let Some(dt) = default_type {
        server = server.with_default_type(dt);
    }
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", port)).await?;
    println!("listening on {}", listener.local_addr()?);
    eprintln!("bdpd — backend '{backend}', scope '{scope_name}', base {base}");
    server.serve(listener).await
}
