//! Capability-gating: reduce a subject's `capabilities()` to a [`CapSet`], and decide per case
//! whether to run or Skip. A scope is tested only on what it advertises; unsupported ops are
//! reported as **Skip**, never Fail. The `Unversioned` marker is a scope-wide relaxation, not a
//! primitive — it flips revision-dependent expectations for the whole subject.

use bdp_primitives::PrimitiveCapabilities as PC;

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
#[derive(Clone, Debug, Default)]
pub struct CapSet {
    present: Vec<CapKind>,
    /// `Unversioned` advertised ⇒ the scope mints no revisions (write refs unpinned, no time-travel
    /// get, no revision-bearing changefeed). Revision cases relax for such a subject.
    pub unversioned: bool,
    /// `Tombstones` advertised ⇒ deletion is TERMINAL: a retired id reads `Erased` (410), a
    /// `create`/`put` over it is `IdentityTaken`, and the id is never reused. NOT advertised ⇒ a
    /// delete frees the id, so the same reads are `NotFound` (404) and a re-create succeeds.
    ///
    /// Note the polarity against `unversioned` above: this one is PRESENCE = the stronger behavior,
    /// because it is an ordinary capability. `unversioned` is presence = the relaxation, because it
    /// mirrors the spec's own `revisionModel` enum. Both appear here, so a case can require either.
    pub tombstones: bool,
    pub create_server_id: bool,
    pub create_client_id: bool,
    pub patch_if_match: bool,
    pub delete_if_match: bool,
}

impl CapSet {
    pub fn from_caps(caps: &[PC]) -> Self {
        let mut s = CapSet::default();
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
                }
                PC::Apply(_) => s.present.push(CapKind::Apply),
                PC::Import(_) => s.present.push(CapKind::Import),
                PC::Evaluate(_) => s.present.push(CapKind::Evaluate),
                PC::Call(_) => s.present.push(CapKind::Call),
                PC::Unversioned(_) => s.unversioned = true,
                PC::Tombstones(_) => s.tombstones = true,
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
        !self.unversioned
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
}

/// Decide whether a case may run against a subject. `None` = run; `Some(reason)` = Skip(reason).
pub fn gate(req: &Requirements, caps: &CapSet) -> Option<String> {
    for k in &req.caps {
        if !caps.has(*k) {
            return Some(format!("unsupported: {k:?} not advertised"));
        }
    }
    if req.needs_versioned && caps.unversioned {
        return Some("relaxed: scope is Unversioned (no revision identity)".to_string());
    }
    if req.needs_unversioned && !caps.unversioned {
        return Some("n/a: scope is versioned".to_string());
    }
    if req.needs_delete_if_match && !caps.delete_if_match {
        return Some("unsupported: delete does not advertise if_match".to_string());
    }
    if req.needs_tombstones && !caps.tombstones {
        return Some("relaxed: scope does not advertise Tombstones (a delete frees the id)".to_string());
    }
    if req.needs_no_tombstones && caps.tombstones {
        return Some("n/a: scope keeps tombstones (deletion is terminal)".to_string());
    }
    None
}
