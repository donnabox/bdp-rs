//! `bd` — a convenience alias for the canonical `bdp` binary (identical behaviour, one source of
//! truth via `include!`). `bdp` stays the canonical name (BDP, the protocol) for docs and
//! unambiguity; `bd` is what an operator with native-beads muscle memory types.
//!
//! COLLISION NOTE: native beads also ships a `bd`. On a PATH with both installed, one shadows the
//! other — the operator chooses which wins (reorder PATH, or install only one). See the crate README.

include!("bdp.rs");
