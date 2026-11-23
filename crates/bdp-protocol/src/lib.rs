//! `bdp-protocol` — a thin BDP HTTP protocol spike over the shared `BdpScope` trait.
//!
//! Two symmetric pieces over the one `bdp_primitives::BdpScope` trait:
//!   1. [`Server`] wraps any `impl BdpScope` and exposes the primitives over HTTP;
//!   2. [`RemoteScope`] ITSELF `impl BdpScope`, calling the server over HTTP — so a remote scope
//!      is drop-in for a local one. That symmetry is the point.
//!
//! v0.2.3 (pin `aa439827`). The binding is normative and lives in core.lumen Appendix D; this crate
//! implements it: the URL space and the `/-/` ACTION FENCE (D.1), the discovery floor (D.2), the
//! write guards as request-line preconditions (D.3), the request/reply context headers (D.5/D.6),
//! the content types (D.7), the status codes (D.8) and the closed Problem-code vocabulary (D.9).
//!
//! WHAT IT COVERS: get, list, create, put, patch, delete and the `/sys/changes` changefeed, with
//! every guard and every problem code. What it does NOT: `revisions`, `export`/`import`,
//! `call`/`cancel` and `push` are routed but answer `capability-not-supported`, and the OPTIONAL
//! body-form spill is routed but refused, because this binding does not advertise it. `resolve` and
//! `apply` are not routed at all — they are `BdpScope` conveniences, not 0.2.3 primitives (`batch`
//! is deferred), and inventing wire routes for them would be inventing protocol.
//!
//! This is no longer the old spike. Two of the spike's findings were OVERTURNED by 0.2.3 and the
//! code says so where it matters: the `:verb` custom-method recommendation lost to the action fence
//! (see `route.rs`), and the `Bead | Generic` representation split — with the externally-tagged
//! wrapper it forced — is gone with the uniform `rep<T>` envelope (see `wire.rs`).

#![allow(async_fn_in_trait)]

pub mod client;
pub mod http;
pub mod route;
pub mod server;
pub mod wire;

pub use bdp_primitives::BdpScope;
pub use client::RemoteScope;
pub use server::Server;
