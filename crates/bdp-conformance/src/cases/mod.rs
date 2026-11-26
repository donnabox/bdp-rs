//! The shared case library. The suite is the union of each module's `cases()`.

pub mod core;
pub(crate) mod feed;
pub mod errors;
pub mod query;
pub mod revision;

use crate::case::Case;

/// Every conformance case, in suite order. (Core primitives + query families + revision/history +
/// error-shapes. Eval / export-import families follow.)
pub fn all() -> Vec<Case> {
    let mut v = core::cases();
    v.extend(query::cases());
    v.extend(revision::cases());
    v.extend(errors::cases());
    v
}
