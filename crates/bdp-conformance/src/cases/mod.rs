//! The shared case library. The suite is the union of each module's `cases()`.

pub mod core;
pub mod query;

use crate::case::Case;

/// Every conformance case, in suite order. (Core primitives + query families. Apply-atomicity
/// cross-backend / revision-history / error-shape / eval / export-import families follow.)
pub fn all() -> Vec<Case> {
    let mut v = core::cases();
    v.extend(query::cases());
    v
}
