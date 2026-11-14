//! Filesystem-backed BDP scope — built in a PARALLEL session (postgres leads; this runs
//! alongside). Same `BdpScope` trait; a DIFFERENT, deliberately simple storage model from the
//! event-sourced postgres store: **one file per resource, 1:1 with its id, current state only**.
//! No invented revision log and no minted revision tokens — history belongs to git (a later cut
//! commits each `apply` as one git commit, and `changes()` reads `git log`). See `store.rs`.
//!
//! Own this crate only (`crates/bdp-fs/*`); the shared trait lives in `bdp-primitives` — raise
//! surface questions with Shelly rather than editing it.
//!
//! Supported primitives (reflected in [`FsScope::capabilities`]): `get`, `resolve`, `list`,
//! `create`, `put`, `patch`, `delete`, `apply`, `changes` (the changefeed = `git log` over the
//! store repo, one commit per `apply`). Everything else keeps the trait's not-implemented default;
//! `pull`/`export`/`import`/`evaluate`/`call` are future cuts. fs also advertises `Unversioned`
//! (write refs are unpinned; revision-dependent behavior is relaxed — git owns history).

use std::path::PathBuf;
use std::sync::Mutex;

use bdp_primitives::*;

mod filter;
mod jsonptr;
mod markdown;
mod store;
mod util;

pub use store::Options as FsOptions;
use store::{CommittedWrite, Inner};

/// A filesystem-backed, opened BDP scope rooted at `root`.
///
/// `self` IS the opened scope: every resource lives under `root/<scope-dir>/resources/`. The
/// `Mutex` serializes writes and guards the in-memory mirror of the directory.
pub struct FsScope {
    pub root: PathBuf,
    pub scope: Scope,
    inner: Mutex<Inner>,
}

impl FsScope {
    /// Open (or create) the on-disk store for `scope` under `root`, with markdown projection ON.
    pub fn open(root: PathBuf, scope: Scope) -> Result<Self, BdpError> {
        Self::open_with(root, scope, FsOptions::default())
    }

    /// Open with explicit [`FsOptions`] (e.g. to turn markdown projection off).
    pub fn open_with(root: PathBuf, scope: Scope, opts: FsOptions) -> Result<Self, BdpError> {
        let inner = Inner::open(&root, scope.clone(), opts)?;
        Ok(Self { root, scope, inner: Mutex::new(inner) })
    }

    /// Back-compat constructor; panics if the store cannot be opened. Prefer [`FsScope::open`].
    pub fn new(root: PathBuf, scope: Scope) -> Self {
        Self::open(root, scope).expect("open FsScope")
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// Crate-internal inspection of the derived edge index for an id (used by tests).
    #[doc(hidden)]
    pub fn edges_for(&self, id: &str) -> Vec<store::EdgeRow> {
        self.lock().edges_for(id)
    }

    /// Map a single committed write to its pinned ref. fs mints no revisions (git owns history), so
    /// the returned `ResourceId` is unpinned (`rev: None`) — the precision principle's sanctioned
    /// relaxation for a non-versioned scope; the base signature still returns a full ref.
    fn single(cw: CommittedWrite) -> BdpResult<ResourceId> {
        let mut out = BdpResult::ok(cw.reference);
        out.protocol.rev = cw.rev;
        out
    }
}

impl BdpScope for FsScope {
    fn capabilities(&self) -> Vec<PrimitiveCapabilities> {
        use ConditionKind::*;
        vec![
            PrimitiveCapabilities::Get(GetCaps { selector: false }),
            PrimitiveCapabilities::Resolve(ResolveCaps { selector: false, max_batch: None }),
            PrimitiveCapabilities::List(ListCaps {
                // Matches supports Substring + Glob (not Regex); IsType is kind-equality only.
                conditions: vec![Compare, Matches, Has, Missing, Contains, ContainsAny, Excludes, IsType],
                selector: false,
                sort: false,
                max_limit: None,
            }),
            PrimitiveCapabilities::Create(CreateCaps { server_allocates_id: true, client_proposed_id: true }),
            PrimitiveCapabilities::Put(PutCaps {}),
            // if_match (revision guard) is unsupported without revisioning.
            PrimitiveCapabilities::Patch(PatchCaps { if_match: false }),
            PrimitiveCapabilities::Delete(DeleteCaps { if_match: false }),
            PrimitiveCapabilities::Apply(ApplyCaps { max_writes: None, acyclicity: false }),
            // Non-versioned scope: git owns history, so every write ref is unpinned (rev: None) and
            // all revision-dependent behavior (pinned-rev get, a revision-bearing changefeed) is
            // relaxed scope-wide. This is the marker that sanctions the unpinned write refs above.
            PrimitiveCapabilities::Unversioned(UnversionedCaps {}),
            // Changefeed = `git log` over the store repo (one commit = one transaction). Windowed
            // vec, no streaming (sse/jsonl) and no filter/selector in this cut.
            PrimitiveCapabilities::Changes(ChangesCaps { sse: false, jsonl: false, filter: false, selector: false }),
        ]
    }

    async fn get(
        &self,
        r: &ResourceId,
        _selector: Option<&Selector>,
    ) -> Result<BdpResult<Representation>, BdpError> {
        let rep = self.lock().get(r)?;
        Ok(BdpResult::ok(rep))
    }

    async fn resolve(
        &self,
        refs: &[ResourceId],
        _selector: Option<&Selector>,
    ) -> Result<BdpResult<Vec<ResolvedRepresentation>>, BdpError> {
        let resolved = self.lock().resolve(refs);
        Ok(BdpResult::ok(resolved))
    }

    async fn list(
        &self,
        filter: &ListFilter,
        page: Page,
    ) -> Result<BdpResult<Vec<ResourceId>>, BdpError> {
        let ids = self.lock().list(filter, &page)?;
        Ok(BdpResult::ok(ids))
    }

    async fn create(
        &self,
        id: Option<Id>,
        body: CreateBody,
    ) -> Result<BdpResult<ResourceId>, BdpError> {
        let mut inner = self.lock();
        let mut results = inner.commit(&[Write::Create { id, body }])?;
        Ok(Self::single(results.remove(0)))
    }

    async fn put(
        &self,
        target: ResourceId,
        body: CreateBody,
    ) -> Result<BdpResult<ResourceId>, BdpError> {
        let mut inner = self.lock();
        let mut results = inner.commit(&[Write::Put { target, body }])?;
        Ok(Self::single(results.remove(0)))
    }

    async fn patch(
        &self,
        target: ResourceId,
        patch: JsonPatch,
        if_rev: Option<Rev>,
    ) -> Result<BdpResult<ResourceId>, BdpError> {
        let mut inner = self.lock();
        let mut results = inner.commit(&[Write::Patch { target, patch, if_rev }])?;
        Ok(Self::single(results.remove(0)))
    }

    async fn delete(
        &self,
        target: ResourceId,
        if_rev: Option<Rev>,
    ) -> Result<BdpResult<ResourceId>, BdpError> {
        let mut inner = self.lock();
        let mut results = inner.commit(&[Write::Delete { target, if_rev }])?;
        Ok(Self::single(results.remove(0)))
    }

    async fn apply(&self, writes: &[Write]) -> Result<BdpResult<Vec<ResourceId>>, BdpError> {
        let mut inner = self.lock();
        let committed = inner.commit(writes)?;
        let results = committed.into_iter().map(|cw| cw.reference).collect();
        Ok(BdpResult::ok(results))
    }

    async fn changes(
        &self,
        page: Page,
        _filter: Option<&ListFilter>,
        _selector: Option<&Selector>,
    ) -> Result<BdpResult<Vec<ChangeEvent>>, BdpError> {
        let (events, cursor, head) = self.lock().changes(&page)?;
        let mut out = BdpResult::ok(events);
        out.protocol.cursor = cursor;
        out.protocol.head = Some(head);
        Ok(out)
    }
}
