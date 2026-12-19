//! The on-disk store behind `FsScope` — a plain 1:1 resource-per-path model. NO invented
//! revisioning: each resource is exactly one file holding its current full state, and history is
//! git's job — the store root is a git repo, each `apply` is one git commit, and `changes()` reads
//! that history straight back out of `git log`.
//!
//! Layout (per opened scope, under `root/<scope-dir>/`):
//! ```text
//!   resources/<encoded-id>.json   one file per resource = its current state (1:1 with the id)
//! ```
//! A write replaces a resource file via temp-then-rename (atomic per file). An `apply` write-set
//! validates every write against an in-memory snapshot BEFORE touching disk, so a write-set that
//! fails validation leaves the store untouched. Writes are serialized by the `Mutex` around `Inner`
//! in `lib.rs`.
//!
//! v0.2.3: the stored record IS the `rep<T>` envelope — `{id, type, authority?,
//! body, metadata, provenance, createdAt}`.
//!
//! THIS SCOPE KEEPS NO TOMBSTONES, and says so by advertising `idModel: Reusable` (by ruling,
//! 2026-11-23). A `delete` unlinks the file and frees the id: a later read is `NotFound` (404, never
//! `Erased`/410) and a re-`create` at the same id succeeds. The spec basis is that a tombstone IS a
//! revision (`delete -> Rev`) and `RevisionModel.unversioned` relaxes every revision-dependent
//! behaviour scope-wide — fs mints no revisions, so it has no tombstone revision to keep. The cost
//! is id-permanence, which that rule does not itself reach, which is why the relaxation is
//! ADVERTISED rather than assumed; git history still records that the id was once used. The
//! versioned backends (pg, inmem) advertise `idModel: Permanent` and are terminal.
//!
//! The name changed under these comments and they were not updated: bdp#416 replaced a
//! per-primitive `Tombstones` capability with id permanence alone, so "not advertising
//! `Tombstones`" described a capability that no longer exists. The BEHAVIOUR this crate implements
//! never changed, and the advertisement was always correct — only the prose named a retired
//! mechanism, which is the kind of staleness that reads as authoritative precisely because it is
//! specific.

use std::collections::HashMap;
use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};

use bdp_primitives::*;
use bytes::Bytes;
use serde::{Deserialize, Serialize};
use serde_json::value::RawValue;
use serde_json::Value;

use crate::util::*;

// =============================================================================
// On-disk serde model — one record per resource, current state only
// =============================================================================

/// The stored `rep<T>` envelope. On-disk keys are the wire spelling (`type`, `authority`, `body`,
/// `createdAt`), so a resource file reads as the representation it is.
#[derive(Clone, Serialize, Deserialize)]
pub struct StoredRep {
    pub id: String,
    /// The type PATH (`PathString`) — "issue/task" for a bead, "text/plain" for content.
    #[serde(rename = "type")]
    pub type_path: String,
    /// Who names `type`; absent ⇒ ad-hoc / server-resolved.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub authority: Option<StoredRef>,
    #[serde(rename = "createdAt")]
    pub created_at: String,
    #[serde(rename = "updatedAt")]
    pub updated_at: String,
    pub body: Box<RawValue>,
    pub metadata: Box<RawValue>,
    pub provenance: StoredProvenance,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct StoredRef {
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub scope: Option<String>,
    pub id: String,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub rev: Option<String>,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct StoredProvenance {
    pub principals: Vec<Value>,
    /// `"create" | "import" | "revive" | "unknown"`. This store never writes `"revive"`.
    pub inception: String,
    #[serde(rename = "committedAt")]
    pub committed_at: String,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub message: Option<String>,
}

/// A derived edge row (the traversal + constraint surface). Two sorts, matching pg/inmem:
///   * a RELATIONSHIP row — the record's `body` carries a structural `source`/`target` pair, so the
///     row's tail IS its `source` and its head IS its `target`, and `edge_id` is the relationship's
///     own id. One hop over this row IS the relationship step.
///   * a §80 HOLDER row — an ordinary ref-shaped body property; `edge_id` is `None` and the tail is
///     the holder itself. The known-ambiguous structural-detection stopgap the pin authorizes.
/// Rebuilt from a record's `body` on every write (kept in memory; git-free, revision-free).
#[derive(Clone, Debug, PartialEq)]
pub struct EdgeRow {
    pub fromprop: String,
    /// `None` ⇒ the holder is the tail; `Some` ⇒ the relationship's `source`.
    pub from_id: Option<String>,
    pub to_scope: String,
    pub to_id: String,
    pub idx: Option<u32>,
    pub family: String,
    /// The relationship resource's own id; `None` for a holder ref-property edge.
    pub edge_id: Option<String>,
}

// =============================================================================
// In-memory state (mirrors the resources/ directory)
// =============================================================================

/// Open-time knobs. `markdown` projection is ON by default: `.md` files with front matter are read
/// as resources (front matter -> body, prose -> `body.body`).
#[derive(Clone, Debug)]
pub struct Options {
    pub markdown: bool,
    pub markdown_type: String,
}

impl Default for Options {
    fn default() -> Self {
        Options { markdown: true, markdown_type: "note".to_string() }
    }
}

/// Which on-disk form a record currently takes. Writes are format-preserving.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Format {
    Json,
    Markdown,
}

pub struct Inner {
    scope: Scope,
    root: PathBuf,    // the store's git repo root (holds every scope-dir)
    rel: String,      // this scope's resources dir, repo-relative: "<scope-dir>/resources"
    git: bool,        // is the store git-backed? (false => writes still work; changes() unavailable)
    res_dir: PathBuf, // root/<scope-dir>/resources
    reps: HashMap<String, StoredRep>,
    edges: HashMap<String, Vec<EdgeRow>>,
    formats: HashMap<String, Format>,
    alloc_counter: u64,
    opts: Options,
}

impl Inner {
    /// Open (or create) the store for `scope` under `root`, loading the current resource files.
    /// JSON files are the store's own authoritative writes; `.md` files are projected in (and lose
    /// to a `.json` of the same id).
    pub fn open(root: &Path, scope: Scope, opts: Options) -> Result<Inner, BdpError> {
        let key = scope_key(&scope);
        let sub = if key.is_empty() { "_this".to_string() } else { sanitize(&key) };
        let res_dir = root.join(&sub).join("resources");
        fs::create_dir_all(&res_dir).map_err(io("create resources dir"))?;
        // History is git's: make the store root a git repo (idempotent) and commit each apply.
        let git = init_git(root);
        let rel = format!("{sub}/resources");

        let mut reps = HashMap::new();
        let mut edges = HashMap::new();
        let mut formats = HashMap::new();
        let mut md_paths = Vec::new();
        for entry in fs::read_dir(&res_dir).map_err(io("read resources dir"))? {
            let entry = entry.map_err(io("read dir entry"))?;
            let path = entry.path();
            match path.extension().and_then(|e| e.to_str()) {
                Some("json") => {
                    let bytes = fs::read(&path).map_err(io("read resource file"))?;
                    let rep: StoredRep = serde_json::from_slice(&bytes).map_err(|e| {
                        BdpError::Backend(format!("resource {} corrupt: {e}", path.display()))
                    })?;
                    let id = rep.id.clone();
                    edges.insert(id.clone(), derive_edges(&id, &rep, &scope_key(&scope)));
                    formats.insert(id.clone(), Format::Json);
                    reps.insert(id, rep);
                }
                Some("md") if opts.markdown => md_paths.push(path),
                _ => {} // skip .tmp and anything else
            }
        }

        // Second pass: project `.md` files, but only for ids a `.json` did not already claim.
        for path in md_paths {
            let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else { continue };
            let id = decode_id(stem);
            if reps.contains_key(&id) {
                continue; // json wins
            }
            let rep = md_rep(&path, &id, &opts.markdown_type)?;
            edges.insert(id.clone(), derive_edges(&id, &rep, &scope_key(&scope)));
            formats.insert(id.clone(), Format::Markdown);
            reps.insert(id, rep);
        }

        Ok(Inner { scope, root: root.to_path_buf(), rel, git, res_dir, reps, edges, formats, alloc_counter: 0, opts })
    }

    fn default_format(&self) -> Format {
        if self.opts.markdown {
            Format::Markdown
        } else {
            Format::Json
        }
    }

    fn in_scope(&self, s: &Scope) -> bool {
        *s == Scope::This || *s == self.scope
    }

    /// Edges currently derived for an id (traversal/constraint surface) — crate-internal inspection.
    pub fn edges_for(&self, id: &str) -> Vec<EdgeRow> {
        self.edges.get(id).cloned().unwrap_or_default()
    }

    // -------------------------------------------------------------------------
    // Reads
    // -------------------------------------------------------------------------

    pub fn check_core_guards(&self, target: &ResourceId, guards: &Guards) -> Result<(), BdpError> {
        self.check_guards("write", target, self.reps.get(&*target.id.0), guards)
    }

    pub fn get(&self, r: &ResourceId) -> Result<Resource, BdpError> {
        if !self.in_scope(&r.scope) {
            return Err(BdpError::NotFound(r.clone()));
        }
        // Pinned revisions are a git concern; this cut tracks current state only.
        let rep = self.reps.get(&*r.id.0).ok_or_else(|| BdpError::NotFound(r.clone()))?;
        Ok(resource_of(rep, &self.scope))
    }

    /// Every slot is `Present` or `Absent`. `Erased` never appears: this scope keeps no tombstones,
    /// so a deleted id is indistinguishable from one never used.
    pub fn resolve(&self, refs: &[ResourceId]) -> Vec<ResolvedResource> {
        refs.iter()
            .map(|r| match (self.in_scope(&r.scope), self.reps.get(&*r.id.0)) {
                (true, Some(rep)) => ResolvedResource::Present(resource_of(rep, &self.scope)),
                _ => ResolvedResource::Absent,
            })
            .collect()
    }

    /// Enumerate resources matching `filter`, ordered by id, paged. Returns head representations
    /// (`rev = None` — this scope is `Unversioned`, so there is no revision identity to pin).
    pub fn list(&self, filter: &Filter, page: &Page) -> Result<Vec<Resource>, BdpError> {
        // One grammar, one validation: a field path's first segment must
        // name an addressable root. Faults `invalid-parameter` rather than silently
        // no-matching or falling through to the body.
        filter.validate_roots()?;
        // A condition beyond the advertised limits (e.g. the Regex matcher fs doesn't advertise) is
        // an OVER-LIMIT request → LimitExceeded, not Unprocessable or not_implemented (by
        // capability ruling). Decided up front so the verdict is independent of the stored data.
        if let Some(detail) = crate::filter::unsupported_condition(filter) {
            // The unsupported dimension is fs's advertised MATCHER set (Substring + Glob, not
            // Regex), not the condition-kind set (fs advertises all kinds). A matcher outside that
            // set is not a bound a smaller request clears, so 400 `invalid-parameter` and not 422
            // (ea2495c6 + ae703386, PR #460). `param` names the Filter the caller sent, matching the field-path
            // refusals; `list` declares [400] and never 422, so the old code answered a status its
            // own operation does not declare.
            return Err(BdpError::InvalidParameter {
                param: "where".into(),
                detail,
            });
        }
        let mut ids: Vec<&String> = self.reps.keys().collect();
        ids.sort();

        let start = page_start(page, &ids);
        let limit = page.limit.map(|l| l as usize).unwrap_or(usize::MAX);

        let mut out = Vec::new();
        for id in ids.into_iter().skip(start) {
            if out.len() >= limit {
                break;
            }
            let rep = &self.reps[id];
            if crate::filter::matches(&query_doc(rep), filter).map_err(BdpError::Unprocessable)? {
                // `resource_of`, the builder `get` and `resolve` already share: bdp#487 pins
                // `list`'s 200 to `ResourcePage`, whose items are `Resource`. The rep is the value
                // the filter just matched against, so the page costs no second lookup.
                out.push(resource_of(rep, &self.scope));
            }
        }
        Ok(out)
    }

    // -------------------------------------------------------------------------
    // Writes — the atomic write-set
    // -------------------------------------------------------------------------

    pub fn commit(&mut self, writes: &[Write]) -> Result<(Vec<CommittedWrite>, Option<Transaction>), BdpError> {
        // Stage against a snapshot so later writes observe earlier ones, and nothing hits disk
        // until the whole set validates (all-or-nothing on validation failure).
        let mut staged: HashMap<String, Option<StoredRep>> = HashMap::new(); // Some=upsert, None=delete
        let mut results: Vec<CommittedWrite> = Vec::new();
        let now = now_rfc3339();

        for w in writes {
            let outcome = self.plan_write(w, &now, &staged)?;
            match outcome {
                Planned::Upsert { rep, result } => {
                    staged.insert(rep.id.clone(), Some(rep));
                    results.push(result);
                }
                Planned::Delete { id, result } => {
                    staged.insert(id, None);
                    results.push(result);
                }
                Planned::Noop { result } => results.push(result),
            }
        }

        // Persist: writes first, then removals (both via atomic per-file ops). Writes are
        // format-preserving (an md-backed record stays md; a new one takes the default format); the
        // other format's file is cleared so an id never has two backing files. Delete removes both,
        // which is what frees the id — see the module note on the advertised relaxation.
        for (id, state) in &staged {
            match state {
                Some(rep) => {
                    let fmt = self.formats.get(id).copied().unwrap_or_else(|| self.default_format());
                    match fmt {
                        Format::Json => {
                            self.write_rep_file(rep)?;
                            if self.opts.markdown {
                                self.remove_file(&self.md_path(id))?;
                            }
                        }
                        Format::Markdown => {
                            self.write_md_file(rep)?;
                            self.remove_file(&self.rep_path(id))?;
                        }
                    }
                }
                None => {
                    self.remove_file(&self.rep_path(id))?;
                    if self.opts.markdown {
                        self.remove_file(&self.md_path(id))?;
                    }
                }
            }
        }

        // Advance in-memory state only after disk succeeds.
        let committed_ids: Vec<String> = staged.keys().cloned().collect();
        let mut deleted: Vec<String> = Vec::new();
        for (id, state) in staged {
            match state {
                Some(rep) => {
                    let fmt = self.formats.get(&id).copied().unwrap_or_else(|| self.default_format());
                    self.edges.insert(id.clone(), derive_edges(&id, &rep, &scope_key(&self.scope)));
                    self.formats.insert(id.clone(), fmt);
                    self.reps.insert(id, rep);
                }
                None => {
                    self.reps.remove(&id);
                    self.edges.remove(&id);
                    self.formats.remove(&id);
                    deleted.push(id);
                }
            }
        }
        // Deleting a STRUCTURAL endpoint cascades to the relationship bound to it: a relationship
        // never outlives its `source`/`target`. Soft refs are NOT cascaded — they tolerate a dangling
        // target (and, in a scope that keeps tombstones, resolve to it).
        self.cascade_structural(&deleted);

        // Record this whole write-set as ONE git commit (one transaction = one commit). History is
        // git's; `changes()` reads it back. A write-set that changed nothing on disk makes no commit.
        let transaction = if self.git { self.git_commit(&committed_ids)? } else { None };
        Ok((results, transaction))
    }

    /// Drop every relationship row structurally bound to a just-deleted id. The relationship
    /// RESOURCE is left alone (deleting it is a write, not a derived effect) — what goes is its
    /// traversability, so a hop never lands on a deleted endpoint.
    fn cascade_structural(&mut self, deleted: &[String]) {
        if deleted.is_empty() {
            return;
        }
        for rows in self.edges.values_mut() {
            rows.retain(|row| match &row.edge_id {
                // A relationship row: structural on BOTH ends, so either endpoint going takes it.
                Some(_) => {
                    !row.from_id.as_ref().map(|f| deleted.contains(f)).unwrap_or(false)
                        && !deleted.contains(&row.to_id)
                }
                // A §80 holder row is a SOFT reference: a dangling target is tolerated.
                None => true,
            });
        }
    }

    fn effective<'a>(&'a self, staged: &'a HashMap<String, Option<StoredRep>>, id: &str) -> Option<&'a StoredRep> {
        match staged.get(id) {
            Some(Some(r)) => Some(r),
            Some(None) => None, // staged for deletion
            None => self.reps.get(id),
        }
    }

    /// Apply the 0.2.3 write guards. Preconditions, never body — each rides the request line.
    ///
    /// `if_revision` is REFUSED: fs advertises `if_match: false` (it mints no revisions, so there is
    /// nothing to compare), and a guard past an advertised bound is `LimitExceeded`, not a silent
    /// pass. `precondition` goes through fs's OWN list lowering (`filter::matches` over the same
    /// query doc `list` filters), so the state guard cannot diverge from `list`.
    fn check_guards(
        &self,
        op: &str,
        target: &ResourceId,
        current: Option<&StoredRep>,
        guards: &Guards,
    ) -> Result<(), BdpError> {
        if guards.if_present || guards.if_revision.is_some() {
            // An advertised-false write guard on an offered primitive: the caller drops the
            // `If-Match` header, and no smaller request succeeds, so 400 `invalid-parameter` and
            // not 422 (ea2495c6 + ae703386, PR #460). NOTE the naming gap: the capability
            // field is `ifMatch` while the spec's parameter is `ifRevision` (header `If-Match`).
            // `param` keeps `ifMatch`, the name the caller read in capabilities.
            return Err(BdpError::InvalidParameter {
                param: "ifMatch".into(),
                detail: format!(
                    "fs is an unversioned scope and advertises ifMatch:false — it mints no \
                     revisions, so there is no revision for `{op}` to match"
                ),
            });
        }
        if guards.if_absent {
            if op != "put" {
                return Err(BdpError::Unprocessable(format!(
                    "ifAbsent (If-None-Match: *) is a `put` guard; {op} must not carry it"
                )));
            }
            if current.is_some() {
                return Err(BdpError::IdentityTaken(target.clone()));
            }
        }
        if let Some(filter) = &guards.precondition {
            filter.validate_roots()?;
            let ok = match current {
                Some(rep) => crate::filter::matches(&query_doc(rep), filter)
                    .map_err(BdpError::Unprocessable)?,
                // No current resource to satisfy the guard.
                None => false,
            };
            if !ok {
                return Err(BdpError::PreconditionFailed {
                    id: target.clone(),
                    detail: "the current resource does not satisfy the precondition filter".into(),
                });
            }
        }
        Ok(())
    }

    fn plan_write(
        &self,
        w: &Write,
        now: &str,
        staged: &HashMap<String, Option<StoredRep>>,
    ) -> Result<Planned, BdpError> {
        w.validate()?;
        match w {
            Write::Create { requested, body } => {
                // THIS STORE MINTS FROM A COUNTER, NOT A UUID, so a prefix mint genuinely can
                // collide: `b-00000001` created exactly under `issue` and then a mint under
                // `issue` would reach the same id. `alloc_id` therefore takes the prefix and
                // tests the WHOLE candidate in its own untaken-loop — the loop that already
                // existed, now asking the right question. Resolving the prefix outside it would
                // have checked the bare leaf and overwritten a resource nobody named.
                let id = match requested {
                    None => Id(self.alloc_id(staged, None).into()),
                    Some(r) => match (r.exact(), r.base()) {
                        (Some(exact), _) => {
                            // A LIVE resource at the name is the only claimant here: this scope
                            // keeps no tombstones, so a deleted id is free again (advertised —
                            // see the module note).
                            if self.effective(staged, &exact.0).is_some() {
                                return Err(BdpError::IdentityTaken(ResourceId::head(
                                    self.scope.clone(),
                                    exact.clone(),
                                )));
                            }
                            exact.clone()
                        }
                        (None, Some(base)) => Id(self.alloc_id(staged, Some(base)).into()),
                        (None, None) => unreachable!("RequestedId has exactly two arms"),
                    },
                };
                let id = id.0.to_string();
                let rep = self.make_rep(&id, body, now, now, "create")?;
                let result = CommittedWrite::minted(&rep, &self.scope);
                Ok(Planned::Upsert { rep, result })
            }
            Write::Put { target, body, guards } => {
                self.require_scope(target)?;
                if guards.revive {
                    return Err(BdpError::InvalidParameter {
                        param: "revive".into(),
                        detail: "this scope advertises `revive: false`: it keeps no tombstones, so \
                                 a deleted id is simply free. Re-send without `revive`."
                            .into(),
                    });
                }
                let id = target.id.0.to_string();
                let existing = self.effective(staged, &id);
                self.check_guards("put", target, existing, guards)?;
                let created = existing.is_none();
                let birth = existing.map(|r| r.created_at.clone()).unwrap_or_else(|| now.to_string());
                let inception = if created { "create" } else { "unknown" };
                let rep = self.make_rep(&id, body, &birth, now, inception)?;
                let result = CommittedWrite::minted(&rep, &self.scope);
                if existing.is_some_and(|cur| state_unchanged(cur, &rep)) {
                    return Ok(Planned::Noop { result });
                }
                Ok(Planned::Upsert { rep, result })
            }
            Write::Patch { target, patch, guards } => {
                self.require_scope(target)?;
                let id = target.id.0.to_string();
                let cur = self.effective(staged, &id).cloned();
                let Some(cur) = cur else { return Err(BdpError::NotFound(target.clone())) };
                self.check_guards("patch", target, Some(&cur), guards)?;

                // ROOT-ADDRESSED patch (0.2.3): the document is the representation, so a pointer
                // names `/body/…`, `/metadata/…`, `/type` or `/authority`. This is the ONLY way
                // `type` and `authority` are mutated. The immutable envelope (`id`, `createdAt`,
                // `provenance`) is not in the document — which is NOT the same as unreachable,
                // since RFC 6902 `add` creates its target. apply_representation_patch refuses any
                // pointer outside the four patchable roots.
                let mut doc = Value::Object(serde_json::Map::new());
                doc["body"] = raw_to_value(&cur.body);
                doc["metadata"] = raw_to_value(&cur.metadata);
                doc["type"] = Value::String(cur.type_path.clone());
                doc["authority"] = match &cur.authority {
                    Some(a) => serde_json::to_value(a).unwrap_or(Value::Null),
                    None => Value::Null,
                };
                let patch_val: Value = serde_json::from_slice(patch.0 .0.as_ref())
                    .map_err(|e| BdpError::Unprocessable(format!("patch is not valid JSON: {e}")))?;
                bdp_jsonpatch::apply_representation_patch(&mut doc, &patch_val).map_err(BdpError::Unprocessable)?;

                let type_path = match doc.get("type") {
                    Some(Value::String(s)) => s.clone(),
                    Some(Value::Null) | None => {
                        return Err(BdpError::Unprocessable("patch removed /type, which is required".into()))
                    }
                    Some(other) => {
                        return Err(BdpError::Unprocessable(format!(
                            "/type must be a type path string, got {other}"
                        )))
                    }
                };
                let authority = match doc.get("authority") {
                    Some(Value::Null) | None => None,
                    Some(v) => Some(serde_json::from_value::<StoredRef>(v.clone()).map_err(|e| {
                        BdpError::Unprocessable(format!("/authority is not a resource ref: {e}"))
                    })?),
                };

                let rep = StoredRep {
                    id: id.clone(),
                    type_path,
                    authority,
                    created_at: cur.created_at.clone(),
                    updated_at: now.to_string(),
                    body: value_to_raw(doc.get("body").cloned().unwrap_or(Value::Null)),
                    metadata: value_to_raw(doc.get("metadata").cloned().unwrap_or(Value::Null)),
                    provenance: StoredProvenance {
                        principals: vec![],
                        inception: "unknown".into(),
                        committed_at: now.to_string(),
                        message: None,
                    },
                };
                let result = CommittedWrite::minted(&rep, &self.scope);
                if state_unchanged(&cur, &rep) {
                    return Ok(Planned::Noop { result });
                }
                Ok(Planned::Upsert { rep, result })
            }
            Write::Delete { target, guards } => {
                self.require_scope(target)?;
                let id = target.id.0.to_string();
                let reference = ResourceId::head(self.scope.clone(), Id(id.as_str().into()));
                let result = CommittedWrite { reference, rev: None };
                let cur = self.effective(staged, &id).cloned();
                self.check_guards("delete", target, cur.as_ref(), guards)?;
                if cur.is_some() {
                    Ok(Planned::Delete { id, result })
                } else {
                    // Idempotent: deleting an absent resource is a no-op success.
                    Ok(Planned::Noop { result })
                }
            }
        }
    }

    fn make_rep(
        &self,
        id: &str,
        body: &CreateBody,
        birth: &str,
        now: &str,
        inception: &str,
    ) -> Result<StoredRep, BdpError> {
        Ok(StoredRep {
            id: id.to_string(),
            type_path: body.r#type.0.to_string(),
            authority: body.authority.as_ref().map(stored_ref),
            created_at: birth.to_string(),
            updated_at: now.to_string(),
            body: raw_from_bytes(body.body.0.as_ref(), "{}")?,
            metadata: match &body.metadata {
                Some(m) => raw_from_bytes(m.0.as_ref(), "{}")?,
                None => RawValue::from_string("{}".to_string()).unwrap(),
            },
            provenance: StoredProvenance {
                principals: vec![],
                inception: inception.to_string(),
                committed_at: now.to_string(),
                message: None,
            },
        })
    }

    fn require_scope(&self, r: &ResourceId) -> Result<(), BdpError> {
        if self.in_scope(&r.scope) {
            Ok(())
        } else {
            Err(BdpError::Unprocessable(format!("ref targets a different scope: {:?}", r.scope)))
        }
    }

    /// Allocate a free id, optionally as a leaf UNDER `base` (`requestedId.kind = "prefix"`).
    ///
    /// The untaken-test is on the WHOLE candidate, prefix included. That is the point of passing
    /// the base in rather than joining the result afterwards: this store's ids are a counter, so
    /// testing the bare leaf and then prefixing it would hand back an id that is free as a leaf
    /// and taken as a child.
    fn alloc_id(&self, staged: &HashMap<String, Option<StoredRep>>, base: Option<&str>) -> String {
        let mut n = self.alloc_counter;
        loop {
            n += 1;
            let leaf = format!("b-{n:08x}");
            let candidate = match base {
                None => leaf,
                Some(base) => RequestedId::under(base, &leaf).0.to_string(),
            };
            let taken = matches!(staged.get(&candidate), Some(Some(_))) || self.reps.contains_key(&candidate);
            if !taken {
                return candidate;
            }
        }
    }

    // -------------------------------------------------------------------------
    // Disk IO (atomic per file via temp-then-rename)
    // -------------------------------------------------------------------------

    fn rep_path(&self, id: &str) -> PathBuf {
        self.res_dir.join(format!("{}.json", encode_id(id)))
    }

    fn md_path(&self, id: &str) -> PathBuf {
        self.res_dir.join(format!("{}.md", encode_id(id)))
    }

    fn write_rep_file(&self, rep: &StoredRep) -> Result<(), BdpError> {
        let bytes = serde_json::to_vec_pretty(rep)
            .map_err(|e| BdpError::Backend(format!("serialize resource: {e}")))?;
        atomic_write(&self.rep_path(&rep.id), &bytes)
    }

    fn write_md_file(&self, rep: &StoredRep) -> Result<(), BdpError> {
        let (front, body) = rep_to_frontmatter(rep);
        let text = crate::markdown::emit(&front, &body);
        atomic_write(&self.md_path(&rep.id), text.as_bytes())
    }

    fn remove_file(&self, path: &Path) -> Result<(), BdpError> {
        match fs::remove_file(path) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(BdpError::Backend(format!("remove resource: {e}"))),
        }
    }

    // --- git-backed history (one commit = one transaction; changes() = git log) --------------

    /// Commit the just-persisted write-set as ONE git commit, scoped to this scope's `resources/`
    /// pathspec (so scopes sharing a root don't sweep each other's staged files — the same lesson
    /// as the cleanroom checkout). A write-set that changed nothing on disk makes no commit.
    fn git_commit(&self, ids: &[String]) -> Result<Option<Transaction>, BdpError> {
        let rel = self.rel.as_str();
        git_capture(&self.root, &["add", "-A", "--", rel])?;
        // Nothing staged under our scope dir => the apply didn't change disk => no commit.
        if git_succeeds(&self.root, &["diff", "--cached", "--quiet", "--", rel]) {
            return Ok(None);
        }
        let mut msg = String::from("apply:");
        for id in ids {
            msg.push(' ');
            msg.push_str(id);
        }
        if ids.is_empty() {
            msg.push_str(" (write-set)");
        }
        let unborn = !git_succeeds(&self.root, &["rev-parse", "--verify", "--quiet", "HEAD"]);
        let mut args: Vec<&str> = vec![
            "-c", "user.email=bdp@localhost",
            "-c", "user.name=BDP fs store",
            "-c", "commit.gpgsign=false",
            "commit", "-q", "-m", msg.as_str(),
        ];
        if !unborn {
            args.push("--");
            args.push(rel);
        }
        git_capture(&self.root, &args)?;
        let sha = git_capture(&self.root, &["rev-parse", "HEAD"])?;
        Ok(Some(Transaction(String::from_utf8_lossy(&sha).trim().into())))
    }

    // The frame file is a sibling of resources. Each boundary has a distinct Git
    // revision, so reopening a store restores the same event order.
    fn frame_path(&self) -> String {
        format!("{}/call-frame.json", self.rel.trim_end_matches("/resources"))
    }

    pub fn append_frame(&self, fields: &RawJson) -> Result<(), BdpError> {
        if !self.git { return Ok(()); }
        let rel = self.frame_path();
        let path = self.root.join(&rel);
        // Never overwrite a pre-existing user file or an uncommitted edit.
        if path.try_exists().map_err(io("inspect frame file"))? {
            let owned = git_capture(&self.root, &["log", "-1", "--format=%s", "--", &rel])?;
            if owned != b"BDP call boundary\n" || !git_succeeds(&self.root, &["diff", "--quiet", "HEAD", "--", &rel]) {
                return Err(BdpError::Backend("reserved frame path is occupied or modified".into()));
            }
        }
        atomic_write(&path, &fields.0)?;
        git_capture(&self.root, &["add", "--", &rel])?;
        git_capture(&self.root, &[
            "-c", "user.email=bdp@localhost", "-c", "user.name=BDP fs store",
            "-c", "commit.gpgsign=false", "commit", "-q", "-m", "BDP call boundary", "--", &rel,
        ])?;
        Ok(())
    }

    /// An export cut names the Git commit at which it was taken.
    pub fn export_cut(&self) -> Option<Cursor> {
        if !self.git {
            return None;
        }
        let out = git_capture(&self.root, &["rev-parse", "HEAD"]).ok()?;
        let hash = String::from_utf8_lossy(&out).trim().to_string();
        if hash.is_empty() {
            return None;
        }
        Some(Cursor(Bytes::from(hash.into_bytes())))
    }

    pub fn changes(&self, page: &Page) -> Result<(Vec<ChangeRecord>, Option<Cursor>, bool), BdpError> {
        if !self.git {
            return Err(BdpError::Backend(
                "changes() needs a git-backed store, but git is unavailable here".into(),
            ));
        }
        let rel = self.rel.as_str();
        // AN UNBORN BRANCH IS ZERO COMMITS, WHICH IS AN EMPTY CHANGEFEED — NOT A BACKEND FAILURE.
        // `git log` exits non-zero on an unborn HEAD ("your current branch 'master' does not have
        // any commits yet"), and that was reaching callers as `Backend(...)` from a store whose
        // only fault is being new. Yielding an empty log instead lets the paging below compute the
        // cursor and `head` in the ONE place that knows the convention, rather than a second
        // early-return spelling them out again.
        //
        // Found by CONSTRUCTION, not by reading: the row was invisible while fs advertises
        // `changes`, because an advertised op is only asked whether it answers `not_implemented`,
        // and a `Backend` error is not that. It surfaced the moment a throwaway remap made the
        // changefeed unadvertised and the probe started asking the other question.
        let frame = self.frame_path();
        let log = if git_succeeds(&self.root, &["rev-parse", "--verify", "--quiet", "HEAD"]) {
            git_capture(&self.root, &["log", "--reverse", "--format=%H%x1f%cI", "--", rel, &frame])?
        } else {
            Vec::new()
        };
        let log = String::from_utf8_lossy(&log);
        let commits: Vec<(String, String)> = log
            .lines()
            .filter_map(|l| {
                let mut it = l.splitn(2, '\u{1f}');
                let sha = it.next()?.trim();
                if sha.is_empty() {
                    return None;
                }
                Some((sha.to_string(), it.next().unwrap_or("").trim().to_string()))
            })
            .collect();

        // Full chronological event list with running ordinals; remember each commit's first ordinal
        // so a sha cursor can resume at a commit boundary.
        let mut all: Vec<ChangeRecord> = Vec::new();
        let mut commit_start: Vec<(String, usize)> = Vec::new();
        for (sha, at) in &commits {
            commit_start.push((sha.clone(), all.len()));
            let ns = git_capture(&self.root, &["show", "--name-status", "--format=", sha, "--", rel, &frame])?;
            let ns = String::from_utf8_lossy(&ns);
            for line in ns.lines() {
                let line = line.trim_end();
                if line.is_empty() {
                    continue;
                }
                let mut parts = line.splitn(2, '\t');
                let status = parts.next().unwrap_or("");
                let path = match parts.next() {
                    Some(p) => p,
                    None => continue,
                };
                if path == frame {
                    let bytes = git_capture(&self.root, &["show", &format!("{sha}:{frame}")])?;
                    let fields: Value = serde_json::from_slice(&bytes).map_err(|e| BdpError::Backend(e.to_string()))?;
                    if !matches!(fields["kind"].as_str(), Some("call-enter" | "call-leave")) {
                        return Err(BdpError::Backend(format!("invalid frame at {sha}")));
                    }
                    all.push(ChangeRecord::CallFrame {
                        ordinal: all.len() as u64 + 1, at: at.clone(),
                        transaction: sha.clone(), fields: RawJson(Bytes::from(bytes)),
                    });
                    continue;
                }
                let op = match status.chars().next() {
                    Some('A') => ChangeOp::Create,
                    Some('D') => ChangeOp::Delete,
                    _ => ChangeOp::Update, // M/T/R/C: the new path's content is an update
                };
                let Some((id, is_md)) = id_from_path(path) else { continue };
                let ord = all.len() as u64 + 1;
                all.push(ChangeRecord::Resource(self.build_event(sha, at, path, &id, op, is_md, ord)?));
            }
        }

        let total = all.len();
        let start = match (&page.after, &page.from) {
            (Some(c), _) => {
                let token = std::str::from_utf8(&c.0).map_err(|_| BdpError::CursorExpired(c.clone()))?;
                if let Ok(ordinal) = token.parse::<u64>() {
                    ordinal.min(total as u64) as usize
                } else {
                    // Older local export cuts used a commit SHA.
                    let pos = commit_start.iter().position(|(sha, _)| sha == token)
                        .ok_or_else(|| BdpError::CursorExpired(c.clone()))?;
                    commit_start.get(pos + 1).map_or(total, |(_, n)| *n)
                }
            }
            (None, Some(o)) => (o.0.saturating_sub(1) as usize).min(total),
            (None, None) => 0,
        };
        let limit = page.limit.unwrap_or(100) as usize;
        let end = start.saturating_add(limit).min(total);

        let window: Vec<ChangeRecord> = all[start..end].to_vec();
        let cursor = window
            .last()
            .map(|e| Cursor(Bytes::from(e.ordinal().to_string())))
            .or_else(|| page.after.clone());
        let head = end >= total;
        Ok((window, cursor, head))
    }

    fn build_event(
        &self,
        sha: &str,
        at: &str,
        path: &str,
        id: &str,
        op: ChangeOp,
        is_md: bool,
        ord: u64,
    ) -> Result<ChangeEvent, BdpError> {
        let subject = ResourceId::head(self.scope.clone(), Id(id.into()));
        let at_ts = Timestamp(at.into());
        if op == ChangeOp::Delete {
            // The file is gone in this commit, so there is no post-image; a delete carries its
            // provenance explicitly instead.
            return Ok(ChangeEvent {
                ordinal: Ordinal(ord),
                at: at_ts.clone(),
                subject,
                subject_kind: None,
                op,
                content: None,
                transaction: Transaction(sha.into()),
                cause: Some(Cause(sha.into())),
                caused_by: None,
                provenance: Some(Provenance {
                    principals: vec![],
                    inception: Inception::Unknown,
                    committed_at: at_ts,
                    message: None,
                    previous_revision: None,
                }),
            });
        }
        // Post-image = the file's content as of this commit, projected the same way the live store does.
        let bytes = git_capture(&self.root, &["show", &format!("{sha}:{path}")])?;
        let rep = if is_md {
            let content = String::from_utf8_lossy(&bytes).into_owned();
            md_rep_from_str(&content, id, &self.opts.markdown_type, at)
        } else {
            serde_json::from_slice::<StoredRep>(&bytes)
                .map_err(|e| BdpError::Backend(format!("post-image {id} corrupt at {sha}: {e}")))?
        };
        Ok(ChangeEvent {
            ordinal: Ordinal(ord),
            at: at_ts,
            subject,
            subject_kind: Some(Kind(rep.type_path.as_str().into())),
            op,
            content: Some(ChangeContent::Full { representation: resource_of(&rep, &self.scope) }),
            transaction: Transaction(sha.into()),
            cause: Some(Cause(sha.into())),
            caused_by: None,
            provenance: None,
        })
    }
}

/// Run a git command in `root`, returning stdout bytes; a non-zero exit is a `Backend` error.
fn git_capture(root: &Path, args: &[&str]) -> Result<Vec<u8>, BdpError> {
    let out = std::process::Command::new("git")
        .arg("-C")
        .arg(root)
        .args(args)
        .output()
        .map_err(|e| BdpError::Backend(format!("git spawn failed: {e}")))?;
    if !out.status.success() {
        return Err(BdpError::Backend(format!(
            "git {} failed: {}",
            args.join(" "),
            String::from_utf8_lossy(&out.stderr).trim()
        )));
    }
    Ok(out.stdout)
}

/// True iff the git command exits 0 — for boolean checks (`diff --cached --quiet`, `rev-parse`).
fn git_succeeds(root: &Path, args: &[&str]) -> bool {
    std::process::Command::new("git")
        .arg("-C")
        .arg(root)
        .args(args)
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

/// Ensure `root` is ITSELF a git repo (never a parent's), initializing if needed. Returns whether
/// git is usable; if false the store still reads/writes but `changes()` is unavailable.
fn init_git(root: &Path) -> bool {
    if root.join(".git").exists() {
        return true;
    }
    git_succeeds(root, &["init", "-q"])
}

/// Recover `(id, is_markdown)` from a repo-relative resource path `<scope-dir>/resources/<enc>.ext`.
fn id_from_path(path: &str) -> Option<(String, bool)> {
    let file = path.rsplit('/').next()?;
    let (stem, ext) = file.rsplit_once('.')?;
    let is_md = match ext {
        "md" => true,
        "json" => false,
        _ => return None,
    };
    Some((decode_id(stem), is_md))
}

/// Build a record by projecting a markdown file: front matter -> `body`, prose -> `body.body`.
/// A reserved `bdp:` front-matter key (written by this store for round-trip fidelity) carries the
/// envelope fields — `type`, `authority`, `createdAt`, `metadata`, `provenance` — and is hoisted out
/// of `body`. A hand-authored file with no `bdp:` key gets defaults (`type` = the configured
/// default, timestamps from the file's mtime, inception `import`).
fn md_rep(path: &Path, id: &str, default_type: &str) -> Result<StoredRep, BdpError> {
    let content = fs::read_to_string(path).map_err(io("read markdown file"))?;
    // A hand-authored file with no `bdp:` key falls back to the file's mtime for timestamps.
    let mtime = fs::metadata(path)
        .and_then(|m| m.modified())
        .map(rfc3339_from_system)
        .unwrap_or_else(|_| now_rfc3339());
    Ok(md_rep_from_str(&content, id, default_type, &mtime))
}

/// The projection core, over raw markdown text with a `fallback_ts` for timestamps absent from a
/// `bdp:` key. Reused by [`md_rep`] (fallback = file mtime) and by `changes()` (fallback = the
/// commit date) so a historical post-image projects exactly like the live file.
fn md_rep_from_str(content: &str, id: &str, default_type: &str, fallback_ts: &str) -> StoredRep {
    let (front, body) = crate::markdown::parse(content);
    let mut props = match front {
        Value::Object(m) => m,
        _ => serde_json::Map::new(),
    };
    let structural = props.remove("bdp");

    let (type_path, authority, created_at, updated_at, metadata, provenance) =
        match structural {
            Some(Value::Object(s)) => {
                let type_path =
                    s.get("type").and_then(Value::as_str).unwrap_or(default_type).to_string();
                let authority = s
                    .get("authority")
                    .and_then(|v| serde_json::from_value::<StoredRef>(v.clone()).ok());
                let created = s.get("createdAt").and_then(Value::as_str).unwrap_or(fallback_ts).to_string();
                let updated = s.get("updatedAt").and_then(Value::as_str).unwrap_or(&created).to_string();
                let metadata = value_to_raw(s.get("metadata").cloned().unwrap_or_else(|| Value::Object(serde_json::Map::new())));
                let provenance = parse_prov(s.get("provenance"), &created);
                (type_path, authority, created, updated, metadata, provenance)
            }
            _ => (
                default_type.to_string(),
                None,
                fallback_ts.to_string(),
                fallback_ts.to_string(),
                value_to_raw(Value::Object(serde_json::Map::new())),
                StoredProvenance { principals: vec![], inception: "import".into(), committed_at: fallback_ts.to_string(), message: None },
            ),
        };

    if type_path.starts_with("memory/") && authority.as_ref().is_some_and(|a| bdp_common::is_memory_authority(&a.id)) {
        // Memory requires a body even when empty. Remove just the emitter's
        // final newline and preserve Markdown indentation and blank lines.
        let exact = content.split_once("\n---\n").map(|(_, text)| {
            text.strip_suffix('\n').unwrap_or(text)
        }).unwrap_or(&body);
        props.insert("body".into(), Value::String(exact.to_owned()));
    } else if !body.is_empty() {
        props.insert("body".to_string(), Value::String(body));
    }

    StoredRep {
        id: id.to_string(),
        type_path,
        authority,
        created_at,
        updated_at,
        body: value_to_raw(Value::Object(props)),
        metadata,
        provenance,
    }
}

/// Serialize a record to a markdown front-matter object + prose: body properties stay top-level, the
/// `body` property becomes the markdown prose, and envelope fields go under the reserved `bdp:` key.
fn rep_to_frontmatter(rep: &StoredRep) -> (serde_json::Map<String, Value>, String) {
    let mut props = match raw_to_value(&rep.body) {
        Value::Object(m) => m,
        _ => serde_json::Map::new(),
    };
    let body = match props.remove("body") {
        Some(Value::String(s)) => s,
        Some(other) => {
            props.insert("body".to_string(), other); // a non-string body stays a body property
            String::new()
        }
        None => String::new(),
    };

    let mut bdp = serde_json::Map::new();
    bdp.insert("type".to_string(), Value::String(rep.type_path.clone()));
    if let Some(a) = &rep.authority {
        bdp.insert("authority".to_string(), serde_json::to_value(a).unwrap_or(Value::Null));
    }
    bdp.insert("createdAt".to_string(), Value::String(rep.created_at.clone()));
    bdp.insert("updatedAt".to_string(), Value::String(rep.updated_at.clone()));
    let meta = raw_to_value(&rep.metadata);
    if !matches!(&meta, Value::Object(m) if m.is_empty()) && !meta.is_null() {
        bdp.insert("metadata".to_string(), meta);
    }
    let mut prov = serde_json::Map::new();
    prov.insert("principals".to_string(), Value::Array(rep.provenance.principals.clone()));
    prov.insert("inception".to_string(), Value::String(rep.provenance.inception.clone()));
    prov.insert("committedAt".to_string(), Value::String(rep.provenance.committed_at.clone()));
    if let Some(m) = &rep.provenance.message {
        prov.insert("message".to_string(), Value::String(m.clone()));
    }
    bdp.insert("provenance".to_string(), Value::Object(prov));

    props.insert("bdp".to_string(), Value::Object(bdp));
    (props, body)
}

fn parse_prov(v: Option<&Value>, created: &str) -> StoredProvenance {
    match v {
        Some(Value::Object(p)) => StoredProvenance {
            principals: p.get("principals").and_then(Value::as_array).cloned().unwrap_or_default(),
            inception: p.get("inception").and_then(Value::as_str).unwrap_or("import").to_string(),
            committed_at: p
                .get("committedAt")
                .and_then(Value::as_str)
                .unwrap_or(created)
                .to_string(),
            message: p.get("message").and_then(Value::as_str).map(str::to_string),
        },
        _ => StoredProvenance { principals: vec![], inception: "import".into(), committed_at: created.to_string(), message: None },
    }
}

enum Planned {
    Upsert { rep: StoredRep, result: CommittedWrite },
    Delete { id: String, result: CommittedWrite },
    Noop { result: CommittedWrite },
}

/// One committed write's observable result, pre-mapped to protocol types. `rev` is `None` — this
/// cut mints no revision tokens (git owns history).
pub struct CommittedWrite {
    pub reference: ResourceId,
    pub rev: Option<Rev>,
}

impl CommittedWrite {
    fn minted(rep: &StoredRep, scope: &Scope) -> Self {
        CommittedWrite {
            reference: ResourceId::head(scope.clone(), Id(rep.id.as_str().into())),
            rev: None,
        }
    }
}

// =============================================================================
// Free helpers
// =============================================================================

/// Whether `new` carries the same state as `cur`, in which case nothing is written: no new
/// timestamp, no git commit, no event (core.lumen#Rev, bdp#816).
fn state_unchanged(cur: &StoredRep, new: &StoredRep) -> bool {
    let authority = |r: &StoredRep| serde_json::to_value(&r.authority).ok();
    cur.type_path == new.type_path
        && authority(cur) == authority(new)
        && bdp_jsonpatch::json_text_equal(cur.body.get(), new.body.get())
        && bdp_jsonpatch::json_text_equal(cur.metadata.get(), new.metadata.get())
}

fn stored_ref(r: &ResourceId) -> StoredRef {
    StoredRef {
        scope: match &r.scope {
            Scope::This => None,
            other => Some(scope_key(other)),
        },
        id: r.id.0.to_string(),
        rev: r.rev.as_ref().map(|v| v.0.to_string()),
    }
}

fn resource_id_of(r: &StoredRef) -> ResourceId {
    ResourceId {
        scope: r.scope.as_deref().map(scope_from_key).unwrap_or(Scope::This),
        id: Id(r.id.as_str().into()),
        rev: r.rev.as_ref().map(|v| Rev(v.as_str().into())),
    }
}

/// The `rep<any>` a read returns. `metadata`/`provenance`/`createdAt` are OPTIONAL on the envelope;
/// only `id`, `type` and `body` are always present.
fn resource_of(rep: &StoredRep, scope: &Scope) -> Resource {
    Resource {
        id: ResourceId::head(scope.clone(), Id(rep.id.as_str().into())),
        authority: rep.authority.as_ref().map(resource_id_of),
        r#type: Kind(rep.type_path.as_str().into()),
        body: raw_json(&rep.body),
        // ALWAYS `None` here, and that is a consequence of this scope's own declared model rather
        // than an omission: it is `Unversioned` + `Reusable`, so a delete unlinks the file and
        // frees the id — it mints no revision, and a tombstone IS a revision. There is no retired
        // state for a read to find; a later read is `NotFound`, never `410`.
        retired: None,
        metadata: Some(raw_json(&rep.metadata)),
        provenance: Some(Provenance {
            principals: rep.provenance.principals.iter().map(|v| Principal(value_to_rawjson(v))).collect(),
            inception: match rep.provenance.inception.as_str() {
                "create" => Inception::Create,
                "import" => Inception::Import,
                "revive" => Inception::Revive,
                // 0.2.3 dropped `"revive"`; an older file carrying it reads back as Unknown.
                _ => Inception::Unknown,
            },
            committed_at: Timestamp(rep.provenance.committed_at.as_str().into()),
            message: rep.provenance.message.clone(),
            previous_revision: None,
        }),
        created_at: Some(Timestamp(rep.created_at.as_str().into())),
        // fs persists every record it holds; it has no ephemeral or intrinsic tier.
        storage_class: Some(StorageClass::Durable),
    }
}

/// The document `list` filters navigate — ROOT-ADDRESSED, and now the WHOLE closed envelope.
///
/// #468 made the filterable roots EXACTLY the nine `rep<T>` members, so this
/// document is built to be the one a read returns: `resource_of` is the read side and every member
/// here mirrors it. That correspondence is the invariant worth protecting — a client filters on
/// what it saw in a `get`, so a member the filter sees differently from the read is a wrong answer
/// with no symptom.
///
/// This backend was RIGHT about which names resolve (it navigated a literal envelope and so
/// answered `["id"]` and `["createdAt"]` while the other two backends fell through to the body)
/// and WRONG about one shape: `id` was the bare id STRING, where the wire's `id` is the object
/// `{scope?, id, rev?}`. A filter on `["id"]` compared against a string would never match the
/// object a client read, and `["id","id"]` — the spelling that names the id itself — resolved to
/// nothing. Resolving the right name to the wrong shape is the quieter half of the same defect.
///
/// THREE MEMBERS ARE ABSENT BY MODEL, not by omission, and each is absent in the read too:
///   * `id.rev` / `id.scope` — this scope is `Unversioned`, so `resource_of` builds a HEAD id
///     (`rev: None`), and `Scope::This` has no wire token. A filter naming either no-matches,
///     which is ordinary absent-sub-member semantics, not a fault.
///   * `provenance.previousRevision` — never stored, never read back.
///   * `retired` — omitted ENTIRELY rather than set to `null`, because this scope is
///     `Unversioned` + `Reusable`: a delete unlinks the file and mints no tombstone, so there is
///     no retired state for either a read or a filter to find. `missing ["retired"]` therefore
///     selects every resource here, which is the truth about this backend.
fn query_doc(rep: &StoredRep) -> Value {
    let mut doc = serde_json::json!({
        "id": { "id": rep.id },
        "type": rep.type_path,
        "body": raw_to_value(&rep.body),
        "metadata": raw_to_value(&rep.metadata),
        "provenance": serde_json::to_value(&rep.provenance).unwrap_or(Value::Null),
        "createdAt": rep.created_at,
        // fs persists every record it holds and has no ephemeral or intrinsic tier — the same
        // unconditional stamp `resource_of` makes.
        "storageClass": "durable",
    });
    // Left out, not set to `null`: a `null` member counts as present.
    if let Some(a) = rep.authority.as_ref().and_then(|a| serde_json::to_value(a).ok()) {
        doc["authority"] = a;
    }
    doc
}

/// Derive edge rows from a record's `body`.
///
/// A body carrying a structural `source`/`target` ref PAIR is a RELATIONSHIP: it contributes exactly
/// ONE row, tail = `source`, head = `target`, `edge_id` = the relationship's own id, family = its
/// type path. So a single hop over the row IS the relationship step — no two-hop join through the
/// edge resource. Any other ref-shaped body property is a §80 holder edge (the interim structural
/// detection the pin authorizes): tail = the holder, `edge_id` = `None`.
fn derive_edges(self_id: &str, rep: &StoredRep, holder_scope: &str) -> Vec<EdgeRow> {
    let mut out = Vec::new();
    let Value::Object(map) = raw_to_value(&rep.body) else { return out };

    if let (Some(src), Some(tgt)) = (map.get("source").and_then(|v| as_ref(v, holder_scope)),
        map.get("target").and_then(|v| as_ref(v, holder_scope))) {
        out.push(EdgeRow {
            fromprop: REL_FROMPROP.to_string(),
            from_id: Some(src.1),
            to_scope: tgt.0,
            to_id: tgt.1,
            idx: None,
            family: rep.type_path.clone(),
            edge_id: Some(self_id.to_string()),
        });
        return out;
    }

    for (prop, val) in map {
        match &val {
            Value::Object(_) => {
                if let Some((scope, id)) = as_ref(&val, holder_scope) {
                    out.push(EdgeRow {
                        fromprop: prop.clone(),
                        from_id: None,
                        to_scope: scope,
                        to_id: id,
                        idx: None,
                        family: prop,
                        edge_id: None,
                    });
                }
            }
            Value::Array(items) => {
                for (i, item) in items.iter().enumerate() {
                    if let Some((scope, id)) = as_ref(item, holder_scope) {
                        out.push(EdgeRow {
                            fromprop: prop.clone(),
                            from_id: None,
                            to_scope: scope,
                            to_id: id,
                            idx: Some(i as u32),
                            family: prop.clone(),
                            edge_id: None,
                        });
                    }
                }
            }
            _ => {}
        }
    }
    out
}

/// The synthetic `fromprop` a relationship row carries: its tail comes from `source`, not from a
/// property of the holder, so there is no holder property to name.
const REL_FROMPROP: &str = "@rel";

/// A reference is a BARE `ResourceId` — a natural-JSON object with a string `id` and an optional
/// `scope` — not a `{"$ref": …}` wrapper (§80). An unscoped ref resolves to the HOLDER's scope
/// rather than to the empty scope (§82), which is why this takes it.
///
/// Both of those landed in `cleanroom` while this branch was being written, and
/// this branch's rewrite of `store.rs` had reverted them — the one real regression the v0.2.3 work
/// would otherwise have carried in. Restored here rather than discovered at merge; `bdp-inmem` and
/// `bdp-postgres` already parse refs this way, so the three backends now agree.
fn as_ref(v: &Value, holder_scope: &str) -> Option<(String, String)> {
    let obj = v.as_object()?;
    let id = obj.get("id")?.as_str()?.to_string();
    let scope = obj.get("scope").and_then(|s| s.as_str()).unwrap_or(holder_scope).to_string();
    Some((scope, id))
}

// ---- RawValue / RawJson / Value bridges --------------------------------------

fn raw_from_bytes(slice: &[u8], default: &str) -> Result<Box<RawValue>, BdpError> {
    if slice.is_empty() || slice.iter().all(|b| b.is_ascii_whitespace()) {
        return Ok(RawValue::from_string(default.to_string()).unwrap());
    }
    serde_json::from_slice::<Box<RawValue>>(slice)
        .map_err(|e| BdpError::Unprocessable(format!("body is not valid JSON: {e}")))
}

fn raw_json(rv: &RawValue) -> RawJson {
    RawJson(Bytes::copy_from_slice(rv.get().as_bytes()))
}

fn raw_to_value(rv: &RawValue) -> Value {
    serde_json::from_str(rv.get()).unwrap_or(Value::Null)
}

fn value_to_raw(v: Value) -> Box<RawValue> {
    serde_json::value::to_raw_value(&v).unwrap_or_else(|_| RawValue::from_string("null".into()).unwrap())
}

fn value_to_rawjson(v: &Value) -> RawJson {
    RawJson(Bytes::from(serde_json::to_vec(v).unwrap_or_else(|_| b"null".to_vec())))
}

// ---- paging ------------------------------------------------------------------

fn page_start(page: &Page, ids: &[&String]) -> usize {
    if let Some(cursor) = &page.after {
        if let Ok(last) = std::str::from_utf8(cursor.0.as_ref()) {
            if let Some(pos) = ids.iter().position(|id| id.as_str() == last) {
                return pos + 1;
            }
        }
        return ids.len();
    }
    if let Some(ord) = &page.from {
        return ord.0 as usize;
    }
    0
}

// ---- fs helpers --------------------------------------------------------------

fn sanitize(key: &str) -> String {
    key.chars().map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '_' }).collect()
}

fn atomic_write(path: &Path, bytes: &[u8]) -> Result<(), BdpError> {
    let tmp = path.with_extension("tmp");
    {
        let mut f = fs::File::create(&tmp).map_err(io("create temp"))?;
        f.write_all(bytes).map_err(io("write temp"))?;
        f.sync_all().map_err(io("sync temp"))?;
    }
    fs::rename(&tmp, path).map_err(io("rename temp"))?;
    Ok(())
}

fn io(ctx: &'static str) -> impl Fn(std::io::Error) -> BdpError {
    move |e| BdpError::Backend(format!("{ctx}: {e}"))
}
