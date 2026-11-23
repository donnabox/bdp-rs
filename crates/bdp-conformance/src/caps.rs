//! Capability-gating: reduce a subject's `capabilities()` to a [`CapSet`], and decide per case
//! whether to run or Skip. A scope is tested only on what it advertises; unsupported ops are
//! reported as **Skip**, never Fail. The `Unversioned` marker is a scope-wide relaxation, not a
//! primitive — it flips revision-dependent expectations for the whole subject.

use bdp_primitives::{IdModel, PrimitiveCapabilities as PC, RevisionModel, ScopeCapabilities};

/// The primitive families a case may require.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CapKind {
    Get,
    Resolve,
    List,
    Changes,
    Pull,
    Export,
    Create,
    Put,
    Patch,
    Delete,
    Apply,
    Import,
    Evaluate,
    Call,
}

/// A subject's advertised surface, flattened for gating.
#[derive(Clone, Debug)]
pub struct CapSet {
    present: Vec<CapKind>,
    /// The scope's DECLARED revision model. Read from `scope_capabilities()`, not inferred from a
    /// marker's presence — which is why there is no polarity to remember any more.
    pub revision_model: RevisionModel,
    /// The scope's DECLARED id model.
    pub id_model: IdModel,
    /// Does the scope retain any record of a retirement? EITHER trait suffices, so this is the
    /// condition under which a `delete` can tell never-existed from already-retired and the
    /// never-existed `404` is reachable at all.
    ///
    /// NOTE FOR WHOEVER TRUSTS A GREEN RUN: no subject in this workspace can distinguish this key
    /// from the narrower `id_model == Permanent`, because the three backends sit on the DIAGONAL of
    /// the model matrix. See the note in `tests/conformance.rs`.
    pub retains_retirement_record: bool,
    pub create_server_id: bool,
    pub create_client_id: bool,
    pub patch_if_match: bool,
    pub delete_if_match: bool,
    /// Does `delete` advertise a guard (`if_match` or `precondition`)? The id model obliges one
    /// under `reusable`.
    pub delete_guarded: bool,
}

impl Default for CapSet {
    fn default() -> Self {
        // No sensible default exists for a DECLARED trait, which is the point — these are only ever
        // populated from a subject's `scope_capabilities()`. The values here are placeholders for
        // the builder and are overwritten on the first line of `from_caps`.
        Self {
            present: Vec::new(),
            revision_model: RevisionModel::Versioned,
            id_model: IdModel::Permanent,
            retains_retirement_record: true,
            create_server_id: false,
            create_client_id: false,
            patch_if_match: false,
            delete_if_match: false,
            delete_guarded: false,
        }
    }
}

impl CapSet {
    pub fn from_caps(caps: &[PC], scope: &ScopeCapabilities) -> Self {
        let mut s = CapSet::default();
        s.revision_model = scope.revision_model;
        s.id_model = scope.id_model;
        s.retains_retirement_record = scope.retains_retirement_record();
        s.delete_guarded = false;
        for c in caps {
            match c {
                PC::Get(_) => s.present.push(CapKind::Get),
                PC::Resolve(_) => s.present.push(CapKind::Resolve),
                PC::List(_) => s.present.push(CapKind::List),
                PC::Changes(_) => s.present.push(CapKind::Changes),
                PC::Pull(_) => s.present.push(CapKind::Pull),
                PC::Export(_) => s.present.push(CapKind::Export),
                PC::Create(cc) => {
                    s.present.push(CapKind::Create);
                    s.create_server_id = cc.server_allocates_id;
                    s.create_client_id = cc.client_proposed_id;
                }
                PC::Put(_) => s.present.push(CapKind::Put),
                PC::Patch(pc) => {
                    s.present.push(CapKind::Patch);
                    s.patch_if_match = pc.if_match;
                }
                PC::Delete(dc) => {
                    s.present.push(CapKind::Delete);
                    s.delete_if_match = dc.if_match;
                    // The id model's guard obligation: a `reusable` scope offering `delete` must
                    // advertise a guard ON delete specifically.
                    s.delete_guarded = dc.if_match || dc.precondition;
                }
                PC::Apply(_) => s.present.push(CapKind::Apply),
                PC::Import(_) => s.present.push(CapKind::Import),
                PC::Evaluate(_) => s.present.push(CapKind::Evaluate),
                PC::Call(_) => s.present.push(CapKind::Call),
                // OPEN enum — an unknown future capability is simply not gated on.
                _ => {}
            }
        }
        s
    }

    pub fn has(&self, k: CapKind) -> bool {
        self.present.contains(&k)
    }

    pub fn versioned(&self) -> bool {
        self.revision_model == RevisionModel::Versioned
    }

    pub fn unversioned(&self) -> bool {
        self.revision_model == RevisionModel::Unversioned
    }

    /// Every advertised primitive family, for the advertised ⟹ implemented check.
    pub fn advertised(&self) -> &[CapKind] {
        &self.present
    }
}

/// What a case needs before it is allowed to run.
#[derive(Clone, Debug, Default)]
pub struct Requirements {
    pub caps: Vec<CapKind>,
    /// Case needs a versioned scope (pinned revs honoured). Skipped on an `Unversioned` subject.
    pub needs_versioned: bool,
    /// Case needs an `Unversioned` scope specifically (tests the relaxation itself).
    pub needs_unversioned: bool,
    /// Case needs `delete` to advertise the `if_match` revision guard.
    pub needs_delete_if_match: bool,
    /// Case needs terminal deletion — the `Tombstones` capability. Skipped on a scope that frees
    /// the id, where the same read is a 404 rather than a 410.
    pub needs_tombstones: bool,
    /// Case needs a scope that does NOT keep tombstones (it tests the relaxation itself).
    pub needs_no_tombstones: bool,
    /// Case needs a scope that retains SOME record of a retirement — `versioned` or `permanent` —
    /// so it can distinguish never-existed from already-retired.
    pub needs_retirement_record: bool,
}

impl Requirements {
    pub fn new(caps: &[CapKind]) -> Self {
        Self { caps: caps.to_vec(), ..Default::default() }
    }
    pub fn versioned(mut self) -> Self {
        self.needs_versioned = true;
        self
    }
    pub fn unversioned(mut self) -> Self {
        self.needs_unversioned = true;
        self
    }
    pub fn delete_if_match(mut self) -> Self {
        self.needs_delete_if_match = true;
        self
    }
    pub fn tombstones(mut self) -> Self {
        self.needs_tombstones = true;
        self
    }
    pub fn no_tombstones(mut self) -> Self {
        self.needs_no_tombstones = true;
        self
    }
    pub fn retirement_record(mut self) -> Self {
        self.needs_retirement_record = true;
        self
    }
}

/// Decide whether a case may run against a subject. `None` = run; `Some(reason)` = Skip(reason).
pub fn gate(req: &Requirements, caps: &CapSet) -> Option<String> {
    for k in &req.caps {
        if !caps.has(*k) {
            return Some(format!("unsupported: {k:?} not advertised"));
        }
    }
    if req.needs_versioned && caps.unversioned() {
        return Some("relaxed: scope is Unversioned (no revision identity)".to_string());
    }
    if req.needs_unversioned && !caps.unversioned() {
        return Some("n/a: scope is versioned".to_string());
    }
    if req.needs_delete_if_match && !caps.delete_if_match {
        return Some("unsupported: delete does not advertise if_match".to_string());
    }
    if req.needs_tombstones && caps.id_model != IdModel::Permanent {
        return Some("relaxed: scope declares idModel: reusable (a delete frees the id)".to_string());
    }
    if req.needs_no_tombstones && caps.id_model != IdModel::Reusable {
        return Some("n/a: scope declares idModel: permanent (deletion is terminal)".to_string());
    }
    if req.needs_retirement_record && !caps.retains_retirement_record {
        return Some(
            "relaxed: scope retains no record of a retirement (unversioned + reusable), so it \
             cannot tell never-existed from already-retired"
                .to_string(),
        );
    }
    None
}
