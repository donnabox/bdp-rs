//! Transports — how a backend becomes a subject. Each drives the case suite on a **single task**
//! (no `spawn`): Direct via a plain await, Protocol/Mixed inside a `tokio::select!` next to the
//! server loop(s), exactly as `bdp-protocol`'s round-trip test does — so the trait's non-`Send`
//! futures are never required to be `Send`.
//!
//! Since Portia's capability-proxying fix, `RemoteScope::connect` fetches the server's real
//! `capabilities()` over the wire (the discovery endpoint) — so the connect must run CONCURRENTLY
//! with the server loop (its discovery GET needs the server already serving). We do the connect
//! inside the suite arm of the `select!`, so both make progress on the one task.

use crate::case::Case;
use crate::report::SubjectReport;
use crate::runner::run_subject;
use crate::subject::Subject;

// The wire transports (Protocol / Mixed) are gated behind `full-grid` because they pull in
// `bdp-protocol` and the fleet backends. v0.2.2 model scrub (Shelly's lane): inmem + postgres are
// exercised via Direct here; the wire columns light up once bdp-protocol is scrubbed to the unified
// Resource too (cross-lane). Direct transport needs no wire and compiles against bdp-primitives alone.
#[cfg(feature = "full-grid")]
use bdp_primitives::BdpScope;
#[cfg(feature = "full-grid")]
use bdp_protocol::{RemoteScope, Server};
#[cfg(feature = "full-grid")]
use tokio::net::TcpListener;

#[cfg(feature = "full-grid")]
use crate::case::Outcome;

#[cfg(feature = "full-grid")]
fn errored(name: &str, detail: String) -> SubjectReport {
    SubjectReport { name: name.to_string(), cap_checks: vec![("transport".into(), Outcome::Errored(detail))], cases: vec![] }
}

/// **Homogeneous trait.** The backend IS the subject; run the suite directly against it.
pub async fn run_direct(name: impl Into<String>, backend: &dyn Subject, cases: &[Case]) -> SubjectReport {
    run_subject(name, backend, cases).await
}

#[cfg(feature = "full-grid")]
/// **Homogeneous protocol.** Stand a `Server` over the backend on loopback and drive the suite
/// through a `RemoteScope` (which proxies the backend's real capabilities on connect) — the same
/// case assertions, now over real HTTP.
pub async fn run_protocol<B>(name: impl Into<String>, backend: B, cases: &[Case]) -> SubjectReport
where
    B: BdpScope,
{
    let name = name.into();
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind loopback");
    let addr = listener.local_addr().expect("local addr");
    let server = Server::new(backend);

    let mut report = None;
    tokio::select! {
        r = server.serve(listener) => { let _ = r; /* server stopped before the suite finished */ }
        rep = async {
            match RemoteScope::connect(addr.to_string()).await {
                Ok(remote) => run_subject(name.clone(), &remote, cases).await,
                Err(e) => errored(&name, format!("RemoteScope::connect (caps discovery) failed: {e:?}")),
            }
        } => { report = Some(rep); }
    }
    report.expect("protocol suite completed")
}

#[cfg(feature = "full-grid")]
/// **Mixed — protocol over protocol.** An outer server fronts a `RemoteScope` that fronts an inner
/// server over the backend; the subject is a `RemoteScope` on the outer. The boundary is crossed
/// twice over real sockets. The inner `RemoteScope` is built with `with_capabilities` (the backend's
/// real caps, captured before the move) so it needs no separate connect handshake; only the subject
/// connects, concurrently with both server loops.
pub async fn run_mixed<B>(name: impl Into<String>, backend: B, cases: &[Case]) -> SubjectReport
where
    B: BdpScope,
{
    let name = name.into();
    let caps = backend.capabilities(); // capture before the move into the inner server
    let scope_caps = backend.scope_capabilities();

    let inner_listener = TcpListener::bind("127.0.0.1:0").await.expect("bind inner");
    let inner_addr = inner_listener.local_addr().expect("inner addr");
    let inner = Server::new(backend);

    let outer_listener = TcpListener::bind("127.0.0.1:0").await.expect("bind outer");
    let outer_addr = outer_listener.local_addr().expect("outer addr");
    let outer = Server::new(RemoteScope::with_capabilities(inner_addr.to_string(), caps, scope_caps));

    let mut report = None;
    tokio::select! {
        r = inner.serve(inner_listener) => { let _ = r; }
        r = outer.serve(outer_listener) => { let _ = r; }
        rep = async {
            match RemoteScope::connect(outer_addr.to_string()).await {
                Ok(remote) => run_subject(name.clone(), &remote, cases).await,
                Err(e) => errored(&name, format!("outer RemoteScope::connect failed: {e:?}")),
            }
        } => { report = Some(rep); }
    }
    report.expect("mixed suite completed")
}
