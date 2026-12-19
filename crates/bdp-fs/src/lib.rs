//! Filesystem-backed BDP scope. Same `BdpScope` trait as the event-sourced postgres store, but a
//! DIFFERENT, deliberately simple storage model: **one file per resource, 1:1 with its id, current
//! state only**. No invented revision log and no minted revision tokens — history belongs to git (a
//! later cut commits each `apply` as one git commit, and `changes()` reads `git log`). See
//! `store.rs`.
//!
//! The shared `BdpScope` trait lives in `bdp-primitives`; this crate owns only `crates/bdp-fs/*`.
//!
//! Supported primitives (reflected in [`FsScope::capabilities`]): `get`, `resolve`, `list`,
//! `create`, `put`, `patch`, `delete`, `apply`, `changes` (the changefeed = `git log` over the
//! store repo, one commit per `apply`). Everything else keeps the trait's not-implemented default;
//! `export` (current state) and `import` (SetCurrent, one-shot) landed 2026-11-24 — fs was the only
//! backend offering neither. `pull`/`evaluate`/`call`/`revisions`/`push`/`cancel` are future cuts,
//! and `revisions` never will be here: it is offered "only by a `versioned` scope". fs advertises
//! `Unversioned`
//! (write refs are unpinned; revision-dependent behavior is relaxed — git owns history).
//!
//! Two ADVERTISED LIMITATIONS distinguish fs from the versioned backends, and both are visible in
//! `capabilities()` rather than assumed: it advertises `idModel: Reusable` (a delete frees the id;
//! see `store.rs`), and it advertises `if_match: false` on every write guard (it mints no revisions,
//! so there is no revision to match).

use std::path::PathBuf;
use std::sync::Mutex;

use bdp_primitives::*;

mod filter;
mod git;
pub use git::GitScope;
#[cfg(feature = "issues")]
mod issues;
#[cfg(feature = "issues")]
pub use issues::MarkdownIssues;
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
    common: bool,
}

impl FsScope {
    pub fn with_common_packages(mut self, enabled: bool) -> Self {
        self.common = enabled;
        self
    }

    /// Open (or create) the on-disk store for `scope` under `root`, with markdown projection ON.
    pub fn open(root: PathBuf, scope: Scope) -> Result<Self, BdpError> {
        Self::open_with(root, scope, FsOptions::default())
    }

    /// Open with explicit [`FsOptions`] (e.g. to turn markdown projection off).
    pub fn open_with(root: PathBuf, scope: Scope, opts: FsOptions) -> Result<Self, BdpError> {
        let inner = Inner::open(&root, scope.clone(), opts)?;
        Ok(Self { root, scope, common: false, inner: Mutex::new(inner) })
    }

    /// Back-compat constructor; panics if the store cannot be opened. Prefer [`FsScope::open`].
    pub fn new(root: PathBuf, scope: Scope) -> Self {
        Self::open(root, scope).expect("open FsScope")
    }

    fn replay_path(&self, key: &[u8;32]) -> PathBuf {
        let digest: String = key.iter().map(|byte| format!("{byte:02x}")).collect();
        self.root.join(".bdp-replay").join(format!("scope-{}", util::encode_id(&util::scope_key(&self.scope)))).join(digest)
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
    fn single(cw: CommittedWrite, transaction: Option<Transaction>) -> BdpResult<ResourceId> {
        let mut out = BdpResult::ok(cw.reference);
        out.protocol.rev = cw.rev;
        out.protocol.transaction = transaction;
        out
    }
}

fn common_snapshot(store: &Inner) -> Result<bdp_common::Snapshot, BdpError> {
    bdp_common::Snapshot::new(store.list(&Filter::default(), &Page::default())?, false)
}

impl BdpScope for FsScope {
    fn types(&self) -> Vec<TypeDecl> {
        if self.common { bdp_common::types(false) } else { vec![] }
    }

    fn operations(&self) -> Vec<OperationDecl> {
        if self.common { bdp_common::operations(false) } else { vec![] }
    }

    async fn call(&self, op: &ResourceId, req: Request) -> Result<BdpResult<CallReply>, BdpError> {
        if !self.common { return Ok(BdpResult::not_implemented()); }
        let mut store = self.lock();
        let before = common_snapshot(&store)?;
        let plan = before.plan(op, &req)?;
        if plan.writes.is_empty() { return plan.reply(&before, None); }
        for write in &plan.writes { before.validate_write(write)?; }
        let (mut results, _) = store.commit(&plan.writes)?;
        let last = results.pop().map(|r| r.reference);
        plan.reply(&common_snapshot(&store)?, last.as_ref())
    }

    fn capabilities(&self) -> Vec<PrimitiveCapabilities> {
        use ConditionKind::*;
        vec![
            PrimitiveCapabilities::Get(GetCaps { selector: false }),
            PrimitiveCapabilities::Resolve(ResolveCaps { selector: false, max_batch: None }),
            PrimitiveCapabilities::List(ListCaps {
                // Matches supports Substring + Glob (not Regex); IsType is kind-equality only.
                conditions: vec![Compare, Matches, Has, Missing, Contains, ContainsAny, Excludes, IsType, Not],
                selector: false,
                sort: false,
                max_limit: None,
            }),
            PrimitiveCapabilities::Create(CreateCaps { server_allocates_id: true, client_proposed_id: true, idempotency_key: false }),
            // 0.2.3 guards: `if_match` (ifRevision) is unsupported without revisioning, so a request
            // carrying one is refused `LimitExceeded` rather than silently passing. `if_none_match`
            // (ifAbsent) and `precondition` need no revision identity, so both are honored —
            // `precondition` through fs's OWN list lowering, so the state guard cannot diverge from
            // `list`. `envelope_spill` is not offered: an over-budget guard gets `request-too-large`.
            PrimitiveCapabilities::Put(PutCaps {
                if_match: false,
                if_none_match: true,
                precondition: true,
                // No tombstones are kept (ids are reusable), so there is nothing to revive.
                revive: false,
            }),
            PrimitiveCapabilities::Patch(PatchCaps { if_match: false, precondition: true }),
            PrimitiveCapabilities::Delete(DeleteCaps { if_match: false, precondition: true }),
            PrimitiveCapabilities::Apply(ApplyCaps { max_writes: None, acyclicity: false }),
            // Changefeed = `git log` over the store repo (one commit = one transaction). Windowed
            // vec, no streaming (sse/jsonl) and no filter/selector in this cut.
            PrimitiveCapabilities::Changes(ChangesCaps { sse: false, jsonl: true, filter: false, selector: false }),
            // Export CURRENT STATE only: `revisions: false` is the honest advertisement for a store
            // that mints none, and a `revisions: true` request is refused `LimitExceeded` rather
            // than served a downgraded stream.
            // `selector: false` — no backend in this workspace implements a selector on ANY read, so
            // this advertisement follows the fact rather than aspiring to it.
            PrimitiveCapabilities::Export(ExportCaps { revisions: false, selector: false }),
            // Import is SetCurrent-only and ONE-SHOT. `window: None` SAYS one-shot rather than
            // merely being it: no admission window is advertised, so a caller is told not to expect
            // resume. `history_restore: false` for the same reason export cannot emit history.
            PrimitiveCapabilities::Import(ImportCaps { history_restore: false, window: None }),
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
        selector: Option<&Selector>,
    ) -> Result<BdpResult<Resource>, BdpError> {
        // GOVERN-THE-FLAG (core.lumen:1654, merged): `GetCaps.selector: false` is advertised, so a
        // supplied selector is DECLINED 400 rather than silently ignored. It bound as `_selector`
        // and returned the full representation with a 200 — the exact "silently ignore the
        // parameter and return an unqualified success" the rule names a conformance defect.
        reject_unsupported_selector(SelectorSite::Get, selector, &self.capabilities())?;
        let store = self.lock();
        let mut rep = store.get(r)?;
        if self.common { common_snapshot(&store)?.decorate(&mut rep); }
        Ok(BdpResult::ok(rep))
    }

    async fn resolve(
        &self,
        refs: &[ResourceId],
        selector: Option<&Selector>,
    ) -> Result<BdpResult<Vec<ResolvedResource>>, BdpError> {
        // Its own site and its own capability field, so the fault does not name `GetCaps.selector`
        // at a caller who asked about `resolve`.
        reject_unsupported_selector(SelectorSite::Resolve, selector, &self.capabilities())?;
        let resolved = self.lock().resolve(refs);
        Ok(BdpResult::ok(resolved))
    }

    async fn list(
        &self,
        filter: &Filter,
        selector: Option<&Selector>,
        page: Page,
    ) -> Result<BdpResult<Vec<Resource>>, BdpError> {
        // THE REFUSAL LIVES HERE, NOT IN THE BINDING. It was HTTP-only, so `direct` subjects
        // accepted and ignored a selector while every `protocol` subject refused one — the same
        // transport-dependent guarantee bdp-rs#5 was. Reads `ListCaps.selector` from this scope's
        // own advertisement, so a scope that later offers one stops refusing by changing its
        // capabilities rather than by someone remembering to delete this line.
        reject_unsupported_selector(SelectorSite::List, selector, &self.capabilities())?;
        // `from` is pull-only (#470), and this backend was the one that HONORED it: `page_start`
        // treats it as an index offset into the id list, so `list` resumed by ordinal here while
        // inmem and postgres ignored it entirely. Refused before the store sees it.
        page.reject_from("list")?;
        // ONE MORE THAN THE WINDOW. `truncated` was `reps.len() >= limit`, which cannot tell a
        // FINAL page that exactly fills the limit from a truncated one — so the last page of every
        // exact-fit walk reported `head: false` and handed back a cursor, and a client looping on
        // `head` asked again for a page it had already finished. Asking the store for `limit + 1`
        // makes the extra row the EVIDENCE that something remains; it never leaves this function.
        // Found by `query/list-walks-to-exhaustion`; the single-page case could not see it.
        let (stored, body) = bdp_common::split_filter(filter, self.common);
        if !body.0.is_empty() {
            filter.validate_roots()?;
            if let Some(detail) = crate::filter::unsupported_condition(filter) {
                return Err(BdpError::InvalidParameter { param: "where".into(), detail });
            }
        }
        let limit = page.limit.filter(|_| body.0.is_empty()).and_then(|n| n.checked_add(1));
        let probe = Page { limit, ..page.clone() };
        let store = self.lock();
        let mut reps = store.list(&stored, &probe)?;
        if self.common {
            bdp_common::decorate_page(&common_snapshot(&store)?, &mut reps, &body)?;
        }
        // THIS STORE ALREADY HONORED `after` (store.rs `page_start` resumes after the cursor's id,
        // and it picked the same last-id encoding the versioned stores have only just adopted) --
        // but it emitted no cursor, so a caller could resume only from a position it had no way to
        // learn. Half a loop: the input was conformant and the output did not close it.
        let truncated = page.limit.is_some_and(|n| reps.len() as u64 > n as u64);
        if truncated {
            reps.truncate(page.limit.unwrap_or(0) as usize);
        }
        // The last id EMITTED, computed after the probe row is dropped.
        let cursor = if truncated {
            reps.last().map(|r| Cursor(bytes::Bytes::from(r.id.id.0.to_string().into_bytes())))
        } else {
            None
        };
        let mut out = BdpResult::ok(reps);
        out.protocol.cursor = cursor;
        out.protocol.head = Some(!truncated);
        Ok(out)
    }

    fn supports_core_write(&self) -> bool { true }

    async fn core_write(&self, target: Option<&ResourceId>, preview: bool, allow_missing: bool, guards: &Guards,
        plan: impl FnOnce(Option<&Resource>) -> Result<Write, BdpError> + Send,
    ) -> Result<(ResourceId, Option<Resource>), BdpError> {
        let mut store = self.lock();
        let old = match target.map(|r| store.get(r)).transpose() {
            Err(BdpError::NotFound(_)) if allow_missing => None,
            other => other?,
        };
        let snapshot = self.common.then(|| common_snapshot(&store)).transpose()?;
        if let Some(target) = target.filter(|_| old.is_some()) {
            if let Some(view) = &snapshot {
                store.check_core_guards(target, &view.stored_guards(target, guards))?;
                view.check_body(target, guards)?;
            } else {
                store.check_core_guards(target, guards)?;
            }
        }
        let mut write = plan(old.as_ref())?;
        if let Some(view) = snapshot {
            bdp_common::prepare(&mut write, old.as_ref(), false)?;
            view.validate_core_write(&mut write)?;
        }
        if preview {
            let Write::Delete { target, .. } = write else {
                return Err(BdpError::Backend("expected delete preview".into()));
            };
            return Ok((target, None));
        }
        let deleting = matches!(write, Write::Delete { .. });
        let (mut results, _) = store.commit(&[write])?;
        let id = results.remove(0).reference;
        let mut receipt = if deleting { None } else { Some(store.get(&id)?) };
        if self.common {
            if let Some(rep) = &mut receipt { common_snapshot(&store)?.decorate(rep); }
        }
        Ok((id, receipt))
    }

    async fn create(
        &self,
        requested: Option<RequestedId>,
        body: CreateBody,
    ) -> Result<BdpResult<ResourceId>, BdpError> {
        let mut inner = self.lock();
        let (mut results, transaction) = inner.commit(&[Write::Create { requested, body }])?;
        Ok(Self::single(results.remove(0), transaction))
    }

    async fn put(
        &self,
        target: ResourceId,
        body: CreateBody,
        guards: Guards,
    ) -> Result<BdpResult<ResourceId>, BdpError> {
        let mut inner = self.lock();
        let (mut results, transaction) = inner.commit(&[Write::Put { target, body, guards }])?;
        Ok(Self::single(results.remove(0), transaction))
    }

    async fn patch(
        &self,
        target: ResourceId,
        patch: JsonPatch,
        guards: Guards,
    ) -> Result<BdpResult<ResourceId>, BdpError> {
        let mut inner = self.lock();
        let (mut results, transaction) = inner.commit(&[Write::Patch { target, patch, guards }])?;
        Ok(Self::single(results.remove(0), transaction))
    }

    async fn delete(
        &self,
        target: ResourceId,
        guards: Guards,
    ) -> Result<BdpResult<ResourceId>, BdpError> {
        let mut inner = self.lock();
        let (mut results, transaction) = inner.commit(&[Write::Delete { target, guards }])?;
        Ok(Self::single(results.remove(0), transaction))
    }

    async fn apply(&self, writes: &[Write]) -> Result<BdpResult<Vec<ResourceId>>, BdpError> {
        let mut inner = self.lock();
        let (committed, transaction) = inner.commit(writes)?;
        let results = committed.into_iter().map(|cw| cw.reference).collect();
        Ok(BdpResult::ok(results).with_protocol(ProtocolMeta { transaction, ..Default::default() }))
    }

    /// export — the current state of this scope as an `ExportRecord` stream (core.lumen#export).
    ///
    /// CURRENT STATE ONLY, and `revisions: true` is REFUSED rather than quietly downgraded. This
    /// store mints no revisions — git owns history — so it advertises `ExportCaps { revisions:
    /// false }`, and a caller asking for a full-history backup must be told. Serving current state
    /// instead would hand them a well-formed stream that silently is not the backup they asked
    /// for, which is the one failure mode an export has no way to reveal later. `LimitExceeded` is
    /// the code for a request past an advertised bound, and it is what this crate already answers
    /// for `ifRevision` on a write for the same reason.
    ///
    /// Built on `list` + `get` rather than on a new scan, so the filter and paging lowering cannot
    /// diverge from `list`'s — the same reason `precondition` is lowered through `list` here.
    async fn export(
        &self,
        filter: &Filter,
        selector: Option<&Selector>,
        revisions: bool,
        page: Page,
    ) -> Result<BdpResult<Vec<ExportRecord>>, BdpError> {
        // rc2 REJECTS `from` ON EXPORT (`a61a499e`, core.lumen#export): "`export` honors only
        // `after`, `limit` and `format` of `request`; `request.filter`, `request.select` and
        // `request.from` are rejected `400` — filtering and projection are the op's own
        // `where`/`select`, and a snapshot resumes by cut `Cursor`, not a fresh ordinal."
        //
        // An ordinal is the wrong coordinate for a snapshot: the cut is a Cursor, and an ordinal
        // handed to a snapshot read would resume against a position in a different ordering from
        // the one the cut fixed. Refused rather than ignored, and refused AT THE TRAIT so the
        // answer does not depend on the transport — the bdp-rs#5 lesson, applied before it can
        // become another instance.
        // `from` IS PULL-ONLY (#470). Was a hand-rolled refusal here at `Unprocessable` (wire
        // `malformed-request`); the shared helper puts it at `invalid-parameter` and applies the
        // same rule to `list` and `revisions`, which did NOT refuse it.
        page.reject_from("export")?;
        if revisions {
            // `revisions` is a caller-supplied query parameter (server.rs reads it) and this
            // scope advertises `ExportCaps.revisions: false`. The caller omits it; no smaller
            // request succeeds, so 400 `invalid-parameter`, not 422 (ea2495c6 + ae703386, PR #460).
            // `export` declares [400] and never 422, so the old code answered a status its own
            // operation does not declare.
            return Err(BdpError::InvalidParameter {
                param: "revisions".into(),
                detail: "this scope is unversioned and mints no revisions, so it cannot export \
                         history; git owns history here. Re-send without `revisions`."
                    .into(),
            });
        }
        let (filtered, projected) = export_projection(filter, selector, revisions)?;
        // THEN the capability: a selector is REFUSED, not ignored. This scope advertises
        // `selector: false`, and an ignored `select` would make the `projected` label above assert a
        // projection that never happened. Mirrors what `changes` already does.
        reject_unsupported_selector(SelectorSite::Export, selector, &self.capabilities())?;
        // Hold the same store lock for the cut, feed position and current rows.
        let store = self.lock();
        let cut = store.export_cut().unwrap_or_else(|| Cursor(bytes::Bytes::new()));
        let change_ordinal = store.changes(&Page {limit:Some(u32::MAX), ..Default::default()})?
            .0.last().map_or(0, ChangeRecord::ordinal);
        let rows = store.list(filter, &page)?;
        let count = rows.len() as u64;
        let mut out = vec![ExportRecord::Begin(ExportBegin {
            cursor: cut, change_ordinal: Some(change_ordinal), filtered, projected,
        })];
        out.extend(rows.into_iter().map(ExportRecord::Record));
        out.push(ExportRecord::End(ExportEnd { count }));
        Ok(BdpResult::ok(out))
    }

    /// import — replay a record stream as current state (core.lumen#import).
    ///
    /// `SetCurrent` only; `HistoryRestore` answers not_implemented and is advertised
    /// `history_restore: false`, because rebuilding a revision chain needs revision identity this
    /// store does not have.
    ///
    /// The truncation check runs AFTER the strategy dispatch and BEFORE the first write, for the
    /// two reasons the other backends give: after, so an un-offered strategy answers
    /// not_implemented rather than a validation fault that would imply the strategy exists; and
    /// before, because "MUST NOT treat it as whole" is not satisfied by a refusal that has already
    /// written half the stream. One `commit` for the whole set, so a refused stream leaves nothing
    /// behind.
    async fn import(
        &self,
        records: &[ExportRecord],
        strategy: ImportStrategy,
    ) -> Result<BdpResult<ImportAck>, BdpError> {
        // A projected stream is refused before anything is applied.
        reject_projected_restore(records)?;
        if strategy.id_root.is_some() {
            // `idRoot` is a caller field this scope does not offer. No smaller stream succeeds —
            // the caller drops `idRoot` — so 400 `invalid-parameter`, not 422 (ea2495c6 + ae703386, PR #460).
            return Err(BdpError::InvalidParameter {
                param: "idRoot".into(),
                detail: "id remapping is not implemented; rc1 does not fix the join semantics, so \
                         this scope declines rather than inventing ids. Re-send without `idRoot`."
                    .into(),
            });
        }
        // Inferred from the stream, not requested. This store advertises `history_restore: false`
        // — and here it could not do otherwise even in principle: rebuilding a revision chain needs
        // revision identity, and this scope is `Unversioned`. Declining beats collapsing a history
        // file to its last revision, which would silently discard what it was handed.
        if ExportRecord::implies_history_restore(records) {
            // NOT 405/501: `import` IS an offered primitive, so `capability-not-supported` is the
            // wrong register — that is the answer for an op a scope does not offer at all. What is
            // not offered here is a MODE of a present op. ae703386 (PR #460, 2026-11-27) settled
            // that collision on the FIXABILITY axis and kept this half of the old reasoning: an
            // un-offered PRIMITIVE is 405, an advertised-false OPTION on an offered primitive is
            // 400 `invalid-parameter`.
            //
            // What a DIFFERENT commit overturned is the other half, and the distinction matters
            // because it is two rulings and not one: ea2495c6 (2026-11-26 13:19 -0800) wrote D.8's
            // 422 MEMBERSHIP TEST — a fault belongs at 422 iff shrinking the request fixes it.
            // This read the advertise/enforce dual as putting the enforce side at `limit-exceeded`;
            // no smaller history stream is accepted here, so 422 was the wrong register. ae703386
            // mentions 422 zero times; it settles 405-vs-400, not 422-vs-400.
            //
            // CAVEAT: rc1 removed the caller's history mode field, so
            // `historyRestore` is a capability field and NOT a wire parameter. `param` names it
            // for lack of anything the caller actually sends; if `param` is meant strictly as a
            // wire parameter, this cell needs its own answer.
            return Err(BdpError::InvalidParameter {
                param: "historyRestore".into(),
                detail: "this scope advertises `historyRestore: false` and is Unversioned, so it \
                         has no revision identity with which to rebuild a chain. Send current \
                         state instead of history."
                    .into(),
            });
        }
        // Before the first write, so a refused stream leaves nothing behind. One `commit` for the
        // whole set, which for this store is also one git commit.
        ExportRecord::check_terminated(records)
            .map_err(|detail| BdpError::Unprocessable(format!("import: {detail}")))?;

        let mut writes = Vec::new();
        let mut results = Vec::new();
        let mut tallies = ImportReport::default();
        let mut ordinal = 0u64;

        for rec in records {
            ordinal += 1;
            let ord = Ordinal(ordinal);
            // Framing lines consume positions but do not increment resource tallies.
            let ExportRecord::Record(res) = rec else {
                results.push(ImportResult::Accepted { ordinal: ord });
                continue;
            };
            if strategy.dedup {
                let probe = ResourceId::head(self.scope.clone(), res.id.id.clone());
                // Presence via `get`, so the dedup decision cannot diverge from what a reader of
                // this store would see — the same reason `precondition` is lowered through `list`.
                let present = matches!(self.lock().get(&probe), Ok(_));
                if present {
                    tallies.skipped += 1;
                    results.push(ImportResult::Deduped { ordinal: ord });
                    continue;
                }
            }
            // A TOMBSTONE RECORD MINTS A TOMBSTONE; it is not written as a null body. rc2
            // (core.lumen#import): "A TOMBSTONE record (`retired: true`, `body: null`) is applied
            // by MINTING the tombstone revision in commit order — history-restore replays a
            // `delete` at that point, not a `create`/`put` of a null body — and a current-state
            // import of a tombstone leaves the id retired."
            //
            // Putting the record verbatim would store a LIVE revision whose body is `null` and
            // leave the id readable, so export-then-import would quietly resurrect every retired
            // resource as a live one serving null. The round-trip LOOKED lossless because until
            // rc2 added `retired` nothing in the stream distinguished the two, so there was no
            // way for this to be wrong — and now there is.
            if res.retired == Some(true) {
                writes.push(Write::Delete { target: ResourceId::head(self.scope.clone(), res.id.id.clone()), guards: Guards::default() });
                tallies.imported += 1;
                results.push(ImportResult::Accepted { ordinal: ord });
                continue;
            }
            writes.push(Write::Put {
                target: ResourceId::head(self.scope.clone(), res.id.id.clone()),
                body: CreateBody {
                    authority: res.authority.clone(),
                    r#type: res.r#type.clone(),
                    body: res.body.clone(),
                    metadata: res.metadata.clone(),
                },
                guards: Guards::default(),
            });
            tallies.imported += 1;
            results.push(ImportResult::Accepted { ordinal: ord });
        }

        if !strategy.dry_run {
            self.lock().commit(&writes)?;
        }
        Ok(BdpResult::ok(ImportAck {
            accepted_through: Ordinal(ordinal),
            credit: 0,
            retry_after: None,
            results,
            complete: true,
            tallies,
        }))
    }

    async fn changes(
        &self,
        page: Page,
        filter: Option<&Filter>,
        selector: Option<&Selector>,
    ) -> Result<BdpResult<Vec<ChangeEvent>>, BdpError> {
        // A SELECTOR IS REFUSED, NOT IGNORED — the same defect as bdp-rs#5 on `revisions`, in the
        // one other place it is ISOLATED. `ChangesCaps { selector: false }` is advertised here, so
        // accepting one leaves a caller unable to tell a projection they asked for from one they
        // did not get. Refused at the TRAIT, because `Subject` is a blanket impl over `BdpScope`
        // and in-process driving is a supported path, so a guard in the binding alone makes the
        // guarantee transport-dependent.
        page.positive_limit()?;
        if selector.is_some() {
            return Err(BdpError::InvalidParameter {
                param: "select".into(),
                detail: "this changefeed does not support `select`; re-send without it".into(),
            });
        }
        if filter.is_some() {
            return Err(BdpError::InvalidParameter {
                param: "where".into(),
                detail: "this changefeed does not support `where`; re-send without it".into(),
            });
        }
        Ok(self.change_log(page).await?.resource_events())
    }

    async fn reserve_call(&self, key: &[u8;32]) -> Result<CallReservation,BdpError> {
        use std::fs;
        let path = self.replay_path(key);
        let dir = path.parent().unwrap();
        let err = |e:std::io::Error| BdpError::Backend(e.to_string());
        fs::create_dir_all(dir).map_err(err)?;
        match fs::File::create_new(&path) {
            Ok(file) => {
                file.sync_all().map_err(err)?;
                fs::File::open(dir).and_then(|d|d.sync_all()).map_err(err)?;
                Ok(CallReservation::Reserved)
            }
            Err(e) if e.kind()==std::io::ErrorKind::AlreadyExists => {
                let bytes=fs::read(path).map_err(err)?;
                Ok(CallReservation::Existing((!bytes.is_empty()).then(||RawJson(bytes.into()))))
            }
            Err(e)=>Err(err(e)),
        }
    }

    async fn finish_call(&self, key: &[u8;32], result: RawJson) -> Result<(),BdpError> {
        use std::{fs,io::Write};
        let path = self.replay_path(key);
        let tmp=path.with_extension("tmp");
        let err=|e:std::io::Error| BdpError::Backend(e.to_string());
        let mut file=fs::File::create_new(&tmp).map_err(err)?;
        file.write_all(&result.0).map_err(err)?;
        file.sync_all().map_err(err)?;
        fs::rename(tmp,&path).map_err(err)?;
        fs::File::open(path.parent().unwrap()).and_then(|d|d.sync_all()).map_err(err)
    }

    async fn append_call_frame(&self, fields: RawJson) -> Result<(), BdpError> {
        self.lock().append_frame(&fields)
    }

    async fn change_log(&self, page: Page) -> Result<BdpResult<Vec<ChangeRecord>>, BdpError> {
        page.positive_limit()?;
        let (events, cursor, head) = self.lock().changes(&page)?;
        let mut out = BdpResult::ok(events);
        out.protocol.cursor = cursor;
        out.protocol.head = Some(head);
        Ok(out)
    }
}
