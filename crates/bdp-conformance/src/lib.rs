//! # BDP conformance — suite + tool
//!
//! One framework that is both the **suite** (shared cases + harness) and the **tool** (point it at
//! a scope, it runs the checks and reports). Keys off the sealed nominal model
//! (`gastownhall/bdp` spec/nolinks @ `b555931c`, resource-model.md §7-8) and the `BdpScope` trait.
//!
//! ## The one idea
//!
//! `BdpScope` IS the conformance surface. A **subject under test** is a `BdpScope`; a **transport**
//! turns a backend into a subject ([`transport`]):
//! - **Direct** — the backend itself (homogeneous *trait*).
//! - **Protocol** — `RemoteScope( Server::new(backend) )` (homogeneous *protocol* over the wire).
//! - **Mixed** — a composition that crosses the boundary more than once (e.g. protocol-over-protocol).
//!
//! A [`Case`] is authored once against a [`Subject`] and never names a transport; the harness runs
//! it under every `(backend × transport)` cell. Agreement across the row proves trait ≡ protocol.
//!
//! ## Why the [`Subject`] facade
//!
//! `BdpScope` uses `async fn` in a trait → not object-safe, so a *runtime* matrix of heterogeneous
//! subjects needs a boxed-future mirror. [`Subject`] is that mirror, with a blanket
//! `impl<S: BdpScope> Subject for S`. Its futures are intentionally **not** `Send`: the harness
//! drives every case on a single task (via `block_on`, or inside a `tokio::select!` next to the
//! server loop for the protocol transports), exactly as `bdp-protocol`'s own round-trip test does —
//! so nothing is ever `spawn`ed across threads and the trait's non-`Send` futures are fine.
//!
//! ## not_implemented vs a real failure
//!
//! Every primitive returns `Result<BdpResult<T>, BdpError>`, giving a three-way the harness leans on:
//! `Ok(value)` = success; `Ok(not_implemented)` = the scope doesn't do this; `Err(BdpError)` = a real
//! error a case asserts on. **Skip** is decided *before* a case runs, by capabilities; a
//! `not_implemented` seen *during* an advertised op is a **Fail** (advertised ⟹ implemented).

use std::future::Future;
use std::pin::Pin;

pub mod caps;
pub mod case;
pub mod cases;
pub mod report;
pub mod runner;
pub mod subject;
pub mod transport;

pub use caps::{CapKind, CapSet, Requirements};
pub use case::{Case, Ctx, Outcome};
pub use report::{Report, SubjectReport};
pub use subject::Subject;

/// A boxed future, deliberately **not** `Send` (see the crate docs — single-task driving).
pub type BoxFut<'a, T> = Pin<Box<dyn Future<Output = T> + 'a>>;
