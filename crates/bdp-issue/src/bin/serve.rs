//! `bdp-issue-serve` — stand up an in-memory Issue backend for play-testing with the `bd` CLI.
//!
//! Binds BOTH :7777 and :8787 to ONE shared in-memory scope by default (so a client pointed at
//! either port reaches the same backend — no connection-refused, no divergent state). Prints a
//! `listening on …` line per port. `--port <p>` overrides the primary (8787 is still bound unless
//! equal); `--only` binds just the primary.

use bdp_inmem::InMemScope;
use bdp_issue::IssueServer;

#[tokio::main(flavor = "current_thread")]
async fn main() -> std::io::Result<()> {
    let mut primary: u16 = 7777;
    let mut scope_name = "inmem".to_string();
    let mut only = false;
    // DEV deployment default (decision B): the scope advertises this so `bd create "x"` → issue/task.
    let mut default_type = Some("issue/task".to_string());
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        match a.as_str() {
            "--port" => primary = args.next().and_then(|s| s.parse().ok()).unwrap_or(primary),
            "--scope" => scope_name = args.next().unwrap_or(scope_name),
            "--default-type" => default_type = args.next().filter(|s| !s.is_empty()),
            "--no-default-type" => default_type = None,
            "--only" => only = true,
            "-h" | "--help" => {
                eprintln!("bdp-issue-serve [--port <p>] [--scope <name>] [--only]");
                return Ok(());
            }
            other => eprintln!("ignoring unknown arg: {other}"),
        }
    }

    let mut ports = vec![primary];
    if !only && primary != 8787 {
        ports.push(8787);
    }

    // The public base names the primary port.
    let base = format!("http://127.0.0.1:{primary}");
    let mut server = IssueServer::named(InMemScope::new(&scope_name), base.clone(), &scope_name);
    if let Some(dt) = default_type {
        server = server.with_default_type(dt);
    }

    let mut listeners = Vec::new();
    for p in &ports {
        let l = tokio::net::TcpListener::bind(("127.0.0.1", *p)).await?;
        println!("listening on {}", l.local_addr()?);
        listeners.push(l);
    }
    eprintln!("bdp-issue reference backend — scope '{scope_name}', base {base}, ports {ports:?}");

    // One shared scope, concurrent accept loops (current-thread runtime, cooperative).
    match listeners.len() {
        1 => server.serve(listeners.pop().unwrap()).await,
        _ => {
            let b = listeners.pop().unwrap();
            let a = listeners.pop().unwrap();
            tokio::try_join!(server.serve(a), server.serve(b)).map(|_| ())
        }
    }
}
