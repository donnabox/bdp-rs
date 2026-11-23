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
//!
//! Two ADVERTISED LIMITATIONS distinguish fs from the versioned backends, and both are visible in
//! `capabilities()` rather than assumed: it does not advertise `Tombstones` (a delete frees the id;
//! see `store.rs`), and it advertises `if_match: false` on every write guard (it mints no revisions,
//! so there is no revision to match).

use std::path::PathBuf;
use std::sync::Mutex;

use bdp_primitives::*;

mod filter;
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
            // 0.2.3 guards: `if_match` (ifRevision) is unsupported without revisioning, so a request
            // carrying one is refused `LimitExceeded` rather than silently passing. `if_none_match`
            // (ifAbsent) and `precondition` need no revision identity, so both are honored —
            // `precondition` through fs's OWN list lowering, so the state guard cannot diverge from
            // `list`. `envelope_spill` is not offered: an over-budget guard gets `request-too-large`.
            PrimitiveCapabilities::Put(PutCaps {
                if_match: false,
                if_none_match: true,
                precondition: true,
            }),
            PrimitiveCapabilities::Patch(PatchCaps { if_match: false, precondition: true }),
            PrimitiveCapabilities::Delete(DeleteCaps { if_match: false, precondition: true }),
            PrimitiveCapabilities::Apply(ApplyCaps { max_writes: None, acyclicity: false }),
            // Changefeed = `git log` over the store repo (one commit = one transaction). Windowed
            // vec, no streaming (sse/jsonl) and no filter/selector in this cut.
            PrimitiveCapabilities::Changes(ChangesCaps { sse: false, jsonl: false, filter: false, selector: false }),
        ]
    }

    /// UNVERSIONED and REUSABLE, both stated outright rather than inferred.
    ///
    /// `Unversioned` because git owns history: this store mints no revisions, so write refs are
    /// unpinned and every revision-dependent behaviour relaxes scope-wide. `Reusable` follows from
    /// it — a tombstone IS a revision, so a scope minting none cannot keep one; a delete unlinks the
    /// file and frees the id, and a later read is `NotFound` (404, never 410).
    ///
    /// The id model obliges a guard: a `Reusable` scope offering `delete` MUST advertise
    /// `ifRevision` or `precondition` ON `delete`, because the hazard is a delete RETRY against an
    /// id recycled in between — and a client cannot learn of it from a failure, since the unsafe
    /// retry SUCCEEDS. This scope satisfies it with `precondition`, which is the only one available
    /// to it: `ifRevision` needs revision identity it does not have. `precondition` pins by CONTENT
    /// instead, which is exactly why the rule accepts it.
    fn scope_capabilities(&self) -> ScopeCapabilities {
        ScopeCapabilities {
            storage_classes: vec![StorageClass::Durable],
            revision_model: RevisionModel::Unversioned,
            id_model: IdModel::Reusable,
            aliases: None,
            body_form_spill: false,
        }
    }

    async fn get(
        &self,
        r: &ResourceId,
        _selector: Option<&Selector>,
    ) -> Result<BdpResult<Resource>, BdpError> {
        let rep = self.lock().get(r)?;
        Ok(BdpResult::ok(rep))
    }

    async fn resolve(
        &self,
        refs: &[ResourceId],
        _selector: Option<&Selector>,
    ) -> Result<BdpResult<Vec<ResolvedResource>>, BdpError> {
        let resolved = self.lock().resolve(refs);
        Ok(BdpResult::ok(resolved))
    }

    async fn list(
        &self,
        filter: &Filter,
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
        guards: Guards,
    ) -> Result<BdpResult<ResourceId>, BdpError> {
        let mut inner = self.lock();
        let mut results = inner.commit(&[Write::Put { target, body, guards }])?;
        Ok(Self::single(results.remove(0)))
    }

    async fn patch(
        &self,
        target: ResourceId,
        patch: JsonPatch,
        guards: Guards,
    ) -> Result<BdpResult<ResourceId>, BdpError> {
        let mut inner = self.lock();
        let mut results = inner.commit(&[Write::Patch { target, patch, guards }])?;
        Ok(Self::single(results.remove(0)))
    }

    async fn delete(
        &self,
        target: ResourceId,
        guards: Guards,
    ) -> Result<BdpResult<ResourceId>, BdpError> {
        let mut inner = self.lock();
        let mut results = inner.commit(&[Write::Delete { target, guards }])?;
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
        _filter: Option<&Filter>,
        _selector: Option<&Selector>,
    ) -> Result<BdpResult<Vec<ChangeEvent>>, BdpError> {
        let (events, cursor, head) = self.lock().changes(&page)?;
        let mut out = BdpResult::ok(events);
        out.protocol.cursor = cursor;
        out.protocol.head = Some(head);
        Ok(out)
    }
}
