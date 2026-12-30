//! `bdp-protocol` — a thin BDP HTTP protocol spike over the shared `BdpScope` trait.
//!
//! Two symmetric pieces over the one `bdp_primitives::BdpScope` trait:
//!   1. [`Server`] wraps any `impl BdpScope` and exposes the primitives over HTTP;
//!   2. [`RemoteScope`] ITSELF `impl BdpScope`, calling the server over HTTP — so a remote scope
//!      is drop-in for a local one. That symmetry is the point.
//!
//! v0.2.3. THERE IS NO GLOBAL SPEC PIN HERE, BY DESIGN, AND THERE WAS ONE UNTIL NOW: this line
//! read "(pin `aa439827`)", a hand-written sha from 2026-11-23 that the spec had left behind twice
//! over — `3cc6f4eb` (11-26) and `7567dd8f` (11-27) — and which PREDATED both rulings this crate
//! now implements (`ea2495c6`, `ae703386`, PR #460). So the header asserted a spec state the code
//! beneath it contradicted.
//!
//! Re-pinning would only reset the clock on the same defect. `bdp-rs` is a separate repository
//! from the spec with no drift gate, so nothing here can DERIVE the current ref either. Provenance
//! therefore lives AT EACH SITE as a sha, a PR and a normative line — all three checkable by
//! anyone — and this header makes no dated claim it cannot keep. The paragraph below already
//! learned this for the capability inventory; the pin sat two lines above it for four days.
//!
//! The binding is normative and lives in core.lumen Appendix D; this crate
//! implements it: the URL space and the `/-/` ACTION FENCE (D.1), the discovery floor (D.2), the
//! write guards as request-line preconditions (D.3), the request/reply context headers (D.5/D.6),
//! the content types (D.7), the status codes (D.8) and the closed Problem-code vocabulary (D.9).
//!
//! WHAT IT COVERS: get, list, create, put, patch, delete and the `/sys/changes` changefeed, with
//! every guard and every problem code.
//!
//! WHAT IT DOES NOT OFFER IS NOT LISTED HERE, DELIBERATELY. This paragraph used to carry an
//! inventory — "`revisions`, `export`/`import`, `call`/`cancel` and `push` … answer
//! `capability-not-supported`" — and by the time anyone read it, three of those five were
//! implemented. `revisions` and `export` answer 200; `import` is routed and implemented. Each was
//! landed by a change that touched the code and not this header, which is what a hand-maintained
//! copy costs: the inventory sat in the FIRST thing a reader sees, telling them three live
//! primitives were unoffered.
//!
//! So the mechanism is stated instead of the membership, and the mechanism cannot go stale: a
//! primitive this scope does not advertise answers **405 `capability-not-supported`** through
//! `not_offered`, and the advertisement is read from the wrapped scope rather than written here —
//! `GET /sys/capabilities` is the answer to "what is offered", by construction. Found by sweeping
//! for numeric and inventory claims in prose after a peer paid the same cost in another header.
//!
//! `resolve` and `apply` are not routed at all, and that is a DESIGN FACT rather than an
//! inventory, so it belongs here: they are `BdpScope` conveniences, not 0.2.3 primitives (`batch`
//! is deferred), and inventing wire routes for them would be inventing protocol. The OPTIONAL
//! body-form spill is routed and refused for the same kind of reason — it is advertised nowhere.
//!
//! This is no longer the old spike. Two of the spike's findings were OVERTURNED by 0.2.3 and the
//! code says so where it matters: the `:verb` custom-method recommendation lost to the action fence
//! (see `route.rs`), and the `Bead | Generic` representation split — with the externally-tagged
//! wrapper it forced — is gone with the uniform `rep<T>` envelope (see `wire.rs`).

#![allow(async_fn_in_trait)]

pub mod client;
pub mod http;
pub mod reflect;
mod rc51;
mod standard;
pub mod route;
pub mod rc811;
pub mod server;
pub mod stdlib;
pub mod wire;
#[cfg(feature = "testing")]
pub mod testing;

pub use bdp_primitives::BdpScope;
pub use client::RemoteScope;
pub use server::Server;

mod stdio;
pub use stdio::STDIO_BASE;

#[cfg(unix)]
pub mod usp;
