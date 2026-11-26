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
/// twice over real sockets — for CAPABILITIES as well as for data.
///
/// IT USED TO CROSS ONCE FOR CAPABILITIES, and that made this transport quietly weaker than its own
/// name. The inner `RemoteScope` was built with `with_capabilities(backend.capabilities())` to skip
/// a handshake, so the inner hop was handed the backend's raw TRAIT capabilities and the
/// trait→wire→trait round trip never happened there. Data crossed twice; discovery crossed once.
///
/// WHAT EXPOSED IT: rc2 made the changefeed advertise as `pull` on the wire while the trait keeps
/// `Changes`. With the shortcut, the inner `RemoteScope` received `C::Changes`, `remote_forwards`
/// (which now matches `C::Pull`) dropped it, nothing re-added `pull`, and the Mixed subject
/// advertised NEITHER — so three behavioural changefeed cases skipped on all three Mixed subjects
/// with `none of [Changes, Pull] advertised`, while the suite read `0 fail`. The capability was not
/// lost by the binding; it was lost by this harness pretending a hop it had not performed.
///
/// So both connects are real now, nested so each happens while the server beneath it is serving.
/// The cost is one extra handshake per Mixed subject; the gain is that "protocol over protocol"
/// describes the discovery path too, which is the only reason this transport exists alongside
/// Protocol.
pub async fn run_mixed<B>(name: impl Into<String>, backend: B, cases: &[Case]) -> SubjectReport
where
    B: BdpScope,
{
    let name = name.into();

    let inner_listener = TcpListener::bind("127.0.0.1:0").await.expect("bind inner");
    let inner_addr = inner_listener.local_addr().expect("inner addr");
    let inner = Server::new(backend);

    let mut report = None;
    tokio::select! {
        r = inner.serve(inner_listener) => { let _ = r; }
        // NESTED, because each connect needs the server beneath it already serving. The inner
        // `RemoteScope` discovers the inner server's capability document over the socket, exactly as
        // the Protocol transport does, so what the outer server then re-advertises is a set that has
        // already made one trait→wire→trait crossing.
        rep = async {
            let inner_remote = match RemoteScope::connect(inner_addr.to_string()).await {
                Ok(r) => r,
                Err(e) => return errored(&name, format!("inner RemoteScope::connect failed: {e:?}")),
            };
            let outer_listener = match TcpListener::bind("127.0.0.1:0").await {
                Ok(l) => l,
                Err(e) => return errored(&name, format!("bind outer: {e:?}")),
            };
            let outer_addr = match outer_listener.local_addr() {
                Ok(a) => a,
                Err(e) => return errored(&name, format!("outer addr: {e:?}")),
            };
            let outer = Server::new(inner_remote);
            tokio::select! {
                r = outer.serve(outer_listener) => { let _ = r; errored(&name, "outer server stopped early".to_string()) }
                rep = async {
                    match RemoteScope::connect(outer_addr.to_string()).await {
                        Ok(remote) => run_subject(name.clone(), &remote, cases).await,
                        Err(e) => errored(&name, format!("outer RemoteScope::connect failed: {e:?}")),
                    }
                } => rep,
            }
        } => { report = Some(rep); }
    }
    report.expect("mixed suite completed")
}
