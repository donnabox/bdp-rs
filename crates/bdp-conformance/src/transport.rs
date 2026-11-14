//! Transports — how a backend becomes a subject. Each drives the case suite on a **single task**
//! (no `spawn`): Direct via a plain await, Protocol/Mixed inside a `tokio::select!` next to the
//! server loop(s), exactly as `bdp-protocol`'s round-trip test does — so the trait's non-`Send`
//! futures are never required to be `Send`.

use bdp_primitives::BdpScope;
use bdp_protocol::{RemoteScope, Server};
use tokio::net::TcpListener;

use crate::case::Case;
use crate::report::SubjectReport;
use crate::runner::run_subject;
use crate::subject::Subject;

/// **Homogeneous trait.** The backend IS the subject; run the suite directly against it.
pub async fn run_direct(name: impl Into<String>, backend: &dyn Subject, cases: &[Case]) -> SubjectReport {
    run_subject(name, backend, cases).await
}

/// **Homogeneous protocol.** Stand a `Server` over the backend on loopback and drive the suite
/// through a `RemoteScope` — the same case assertions, now over real HTTP.
pub async fn run_protocol<B>(name: impl Into<String>, backend: B, cases: &[Case]) -> SubjectReport
where
    B: BdpScope,
{
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind loopback");
    let addr = listener.local_addr().expect("local addr");
    let server = Server::new(backend);
    let remote = RemoteScope::new(addr.to_string());

    let mut report = None;
    tokio::select! {
        r = server.serve(listener) => { let _ = r; /* server stopped before the suite finished */ }
        rep = run_subject(name, &remote, cases) => { report = Some(rep); }
    }
    report.expect("protocol suite completed")
}

/// **Mixed — protocol over protocol.** An outer server fronts a `RemoteScope` that fronts an inner
/// server over the backend; the subject is a `RemoteScope` on the outer. The boundary is crossed
/// twice, proving the wire mapping is faithful under composition. All three futures (both server
/// loops + the suite) run on one task via `select!`.
pub async fn run_mixed<B>(name: impl Into<String>, backend: B, cases: &[Case]) -> SubjectReport
where
    B: BdpScope,
{
    let inner_listener = TcpListener::bind("127.0.0.1:0").await.expect("bind inner");
    let inner_addr = inner_listener.local_addr().expect("inner addr");
    let inner = Server::new(backend);

    let outer_listener = TcpListener::bind("127.0.0.1:0").await.expect("bind outer");
    let outer_addr = outer_listener.local_addr().expect("outer addr");
    let outer = Server::new(RemoteScope::new(inner_addr.to_string()));

    let remote = RemoteScope::new(outer_addr.to_string());

    let mut report = None;
    tokio::select! {
        r = inner.serve(inner_listener) => { let _ = r; }
        r = outer.serve(outer_listener) => { let _ = r; }
        rep = run_subject(name, &remote, cases) => { report = Some(rep); }
    }
    report.expect("mixed suite completed")
}
