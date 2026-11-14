//! The shared case library. The suite is the union of each module's `cases()`.

pub mod core;

use crate::case::Case;

/// Every conformance case, in suite order. (First slice: core primitives. Revision / error-shape /
/// apply-atomicity-cross-backend / eval / export-import families follow.)
pub fn all() -> Vec<Case> {
    core::cases()
}
