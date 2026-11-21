//! `bdp-issue` — the Issue PACK + a v0.2.3 `rep<T>` HTTP server for Issue play-testing.
//!
//! - [`wire`] — the v0.2.3 `rep<T>` wire DTOs (`{id, type, authority?, body, …}`) + Request/Reply/
//!   Outcome for `call`. This is the NEW shape (spec `lydia/cli-spec-v0.2`), distinct from the
//!   `bdp-protocol` spike's OLD `{kind, type:ref, properties}` DTOs.
//! - [`pack`] — the issue `call` operations (claim/close/ready/dep-add …) over a generic scope.
//! - [`server`] — the HTTP server that serves the Issue wire from one `InMemScope`.
//!
//! The wire CONTRACT (routes + JSON shapes + the ⚑ spec questions) is in
//! `side-session-notes/.../bdp-backend-WIRE-CONTRACT.md`.

pub mod catalog;
pub mod pack;
pub mod server;
pub mod wire;

pub use server::IssueServer;

#[cfg(test)]
mod tests;
