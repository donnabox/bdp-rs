//! Filesystem-backed BDP scope — built in a PARALLEL session (postgres leads; this runs
//! alongside). Same `BdpScope` trait, same event-sourced model: an append-only revision log on
//! disk is the source of truth, with a derived edges index; a write is an atomic log-append +
//! index update; the changefeed is the log tailed by a cursor.
//!
//! Placeholder so the workspace compiles. The `FsScope` impl lands here. Own this crate only
//! (`crates/bdp-fs/*`); the shared trait lives in `bdp-primitives` — do not edit it, raise
//! surface questions with Shelly.

use bdp_primitives::*;
use std::path::PathBuf;

/// A filesystem-backed, opened BDP scope rooted at `root`.
pub struct FsScope {
    pub root: PathBuf,
    pub scope: Scope,
}

impl FsScope {
    pub fn new(root: PathBuf, scope: Scope) -> Self {
        Self { root, scope }
    }
}

impl BdpScope for FsScope {
    fn capabilities(&self) -> Vec<PrimitiveCapabilities> {
        vec![PrimitiveCapabilities::Get(GetCaps { selector: false })]
    }

    async fn get(
        &self,
        _r: &ResourceId,
        _selector: Option<&Selector>,
    ) -> Result<BdpResult<Representation>, BdpError> {
        Err(BdpError::Backend("FsScope::get not wired yet".into()))
    }
}
