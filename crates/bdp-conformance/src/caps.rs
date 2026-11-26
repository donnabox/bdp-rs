//! Capability-gating: reduce a subject's `capabilities()` to a [`CapSet`], and decide per case
//! whether to run or Skip. A scope is tested only on what it advertises; unsupported ops are
//! reported as **Skip**, never Fail.
//!
//! The revision and id models are NOT primitives and not markers among them: they are scope-wide
//! traits read from `scope_capabilities()`, where each is a required field stated outright. They
//! flip revision- and retirement-dependent expectations for the whole subject, so they are gated on
//! as DECLARED values rather than inferred from a marker's presence — which is why there is no
//! polarity to remember.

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
    /// Both of these are in `CoreCapabilities`' eleven, so unlike `Call` they gate on a core
    /// capability record — nothing packaged, no stand-in needed. `Cancel` is deliberately absent:
    /// it is a core PRIMITIVE whose capability record is packaged beside `call`'s, so it has no
    /// core advertisement to read and is unmeasurable by design rather than by omission.
    Revisions,
    Push,
    // `Call` ABOVE GATES ON A STAND-IN, and this says so rather than letting it read as a fact.
    //
    // `call` is a core primitive (§3.3's index, `kind = "primitive"`, two normative lines) whose
    // CAPABILITY RECORD is packaged beside `cancel`'s, so `CoreCapabilities` carries no
    // advertisement for it. `CapKind::Call` therefore cannot gate the way the eleven do, and it
    // currently reads `PrimitiveCapabilities::Call` — which exists for historical reasons, not
    // because core advertises `call`.
    //
    // Keeping it is the only option that leaves `call` probeable in BOTH directions: gating on
    // anything other than advertised-ness abandons the advertised⟹implemented /
    // unadvertised⟹not_implemented pair, which is the entire point of the probe.
    //
    // EXPIRY, named so it cannot rot into a claim: this stand-in retires when a PACKAGE capability
    // surface exists for the operations package. Until then the honest statement is "core does not
    // advertise this; the suite is standing in."
    //
    // `cancel` gets the same treatment WITH its coverage and not before. An unexercised stand-in,
    // sitting there ahead of the thing it stands in for, is indistinguishable from a real
    // capability record — which is the failure this label exists to prevent.
    // (Ratified by Lydia, 2026-11-24.)
}

impl CapKind {
    /// EVERY family, so the runner's consistency probe can iterate the enum instead of a
    /// hand-written list.
    ///
    /// The probe used to walk a literal array of eight with a `_ => continue` arm. `Pull`, `Export`,
    /// `Import`, `Evaluate` and `Call` were therefore never probed in EITHER direction, while inmem
    /// and postgres both advertised and implemented `Export` and `Import` — the advertised-implies-
    /// implemented check that the suite leans on covered 9 of the then-14 families and said so nowhere. A
    /// family absent from a hand-written list is invisible; a family absent from this array now
    /// fails `all_lists_every_capkind` (a `#[cfg(test)]` item, so named rather than linked —
    /// rustdoc cannot resolve a link to it), and a family with no probe arm fails the build.
    ///
    /// THE REMAINING HOLE, AND NO COUNT CAN HOLD IT. Those guards close the gap between this array
    /// and the probe. They cannot close the gap between this array and `BdpScope`, and three live
    /// methods currently sit in it:
    ///
    /// | method | state |
    /// |---|---|
    /// | `revisions` | **RESOLVED** — `PrimitiveCapabilities::Revisions` landed, family added below |
    /// | `push` | **RESOLVED** — `PrimitiveCapabilities::Push` landed, family added below |
    /// | `cancel` | present on `BdpScope`, **unmeasurable BY DESIGN** — see below |
    ///
    /// They are not covered, not skipped and not counted — they are INVISIBLE, which is a different
    /// thing and a worse one, because invisibility is indistinguishable from absence in every figure
    /// the suite reports. The mechanism: `CapSet::from_caps` maps `PrimitiveCapabilities` variants
    /// onto `CapKind` one for one, so a family with no `PrimitiveCapabilities` counterpart can never
    /// enter the advertised set. `bdp-primitives` has no `Revisions`/`Push`/`Cancel` variants, so
    /// adding them HERE first would create families whose `adv` is permanently false — the probe
    /// would then assert that every subject must answer `not_implemented` for `revisions`, which is
    /// true only until a backend implements it.
    ///
    /// So the order is `PrimitiveCapabilities` first, then this array, the dense index, the `Subject`
    /// mirror and a probe arm. Written down here rather than in a tracker because this array is
    /// where someone looks when they ask what the suite measures, and the answer is incomplete in a
    /// way that no total will ever reveal. `resolve_alias` sat in exactly this hole until it was
    /// retired, and nothing in the grid noticed it go.
    ///
    /// `revisions` and `push` were only ever PENDING, and they are now in: both sit in
    /// `CoreCapabilities`' eleven, so each gates on a core capability record like the other nine.
    ///
    /// `cancel` is the one that stays out, and the distinction matters. It is a core PRIMITIVE —
    /// §3.3's index lists it, with `kind = "primitive"` and its own normative text — but its
    /// capability record is PACKAGED beside `call`'s, so core carries no advertisement for it to
    /// read. That is three statuses, not two: core-with-a-core-record (the eleven),
    /// core-with-a-packaged-record (`call`, `cancel`), and not-a-primitive-at-all (`apply`,
    /// `resolve`, `evaluate`, absent from the index). A ruling that excludes the third does not
    /// reach the second, which is a conflation that cost two sessions an hour: "not in
    /// `CoreCapabilities`" is not "not core", and the two come apart for exactly `call` and
    /// `cancel`.
    pub const ALL: [CapKind; 16] = [
        CapKind::Get,
        CapKind::Resolve,
        CapKind::List,
        CapKind::Changes,
        CapKind::Pull,
        CapKind::Export,
        CapKind::Create,
        CapKind::Put,
        CapKind::Patch,
        CapKind::Delete,
        CapKind::Apply,
        CapKind::Import,
        CapKind::Evaluate,
        CapKind::Call,
        CapKind::Revisions,
        CapKind::Push,
    ];

    /// A dense index per variant, for the exhaustiveness test alone.
    ///
    /// The match is exhaustive, so adding a `CapKind` fails to compile HERE — under `cargo test`,
    /// which is where this is compiled at all, and that is the prompt to add it to
    /// [`CapKind::ALL`] and give it a probe arm in the runner. The runner's own match is exhaustive
    /// too, so a plain `cargo build` catches a missing probe; this catches a variant left out of
    /// `ALL`, which nothing else would.
    #[cfg(test)]
    fn dense_index(self) -> usize {
        match self {
            CapKind::Get => 0,
            CapKind::Resolve => 1,
            CapKind::List => 2,
            CapKind::Changes => 3,
            CapKind::Pull => 4,
            CapKind::Export => 5,
            CapKind::Create => 6,
            CapKind::Put => 7,
            CapKind::Patch => 8,
            CapKind::Delete => 9,
            CapKind::Apply => 10,
            CapKind::Import => 11,
            CapKind::Evaluate => 12,
            CapKind::Call => 13,
            CapKind::Revisions => 14,
            CapKind::Push => 15,
        }
    }
}

/// A subject's advertised surface, flattened for gating.
#[derive(Clone, Debug)]
/// EVERY FIELD HERE IS PRIVATE, AND THAT IS THE POINT — it is what makes the compiler catch a gate
/// nobody reads.
///
/// `delete_guarded` used to live here: computed from `DeleteCaps` in `from_caps`, three writes and
/// ZERO reads. It looked like the id model's guard obligation was modelled, while the obligation was
/// actually enforced by the `errors/reusable-scope-guards-delete` case reading `capabilities()`
/// itself — so narrowing the field for bdp#416 was an edit with no observable effect, and a green
/// run could not have told anyone. `patch_if_match` was dead the same way. TWO instances of one
/// defect in this struct, both found by hand, by reading code for an unrelated reason.
///
/// WHY FIELD-LEVEL `dead_code` NEVER CATCHES THEM, established by experiment and not by reasoning —
/// I got this wrong twice before measuring it, so the finding is stated with its evidence:
///
/// **rustc counts an ASSIGNMENT as a use.** Every flag here is populated by `from_caps` writing
/// `s.flag = ..`, and that write alone marks the field used. A field written and never read is NOT
/// reported. Two probe fields added to this very struct settle it — one merely constructed, one also
/// assigned, neither ever read:
///
/// ```text
///   constructed, never read, never assigned   -> warning: field is never read
///   constructed, ASSIGNED, never read         -> NO WARNING
/// ```
///
/// Reduced to 14 lines outside this workspace (rustc 1.97.1, editions 2021 and 2024) with the same
/// result. So for a struct of this shape, field privacy buys nothing: `delete_guarded` and
/// `patch_if_match` were invisible because they were assigned, and they would have stayed invisible
/// had they been private from birth.
///
/// Two explanations to NOT believe, both of which were offered and both wrong: that `derive(Debug)`
/// or `derive(Clone)` suppresses the lint (it does not — the probes above carry both), and that the
/// `pub` on the fields was the whole problem (the probe field was private and still silent).
///
/// What DOES work is the ACCESSOR level. Every flag is private and reached only through a
/// `pub(crate)` accessor that `gate` itself calls, so a flag that stops being gated on leaves its
/// accessor UNCALLED — and an uncalled `pub(crate)` method is reported, since `pub(crate)` is not
/// public API. Verified in both directions: removing the runner's one call made the compiler name
/// `create_server_id`, and the `pub` → `pub(crate)` switch immediately exposed a THIRD dead item,
/// `versioned()`, then a fourth in `Requirements`. Four dead items here in all — two found by a
/// person, two by the compiler within seconds of the check existing.
///
/// So "zero warnings" here now carries information it did not carry before. Keep it that way: a new
/// gate goes in as a private field PLUS a `pub(crate)` accessor that `gate` calls, never as a `pub`
/// field and never read directly.
pub struct CapSet {
    present: Vec<CapKind>,
    /// The scope's DECLARED revision model. Read from `scope_capabilities()`, not inferred from a
    /// marker's presence — which is why there is no polarity to remember any more.
    revision_model: RevisionModel,
    /// The scope's DECLARED id model.
    id_model: IdModel,
    /// Does the scope retain any record of a retirement — the condition under which a `delete` can
    /// tell never-existed from already-retired, and so under which the never-existed `404` is
    /// reachable at all? Since bdp#416 this is exactly `id_model == Permanent`: the retirement
    /// record is the retired-id accounting, and `versioned` + `reusable` is forbidden, so there is
    /// no scope whose only record is a tombstone revision.
    ///
    /// NOTE FOR WHOEVER TRUSTS A GREEN RUN: no subject here exercises `unversioned` + `permanent`,
    /// the cell where the id accounting is the ONLY record. The three backends sit on the DIAGONAL
    /// of the model matrix, so a green run cannot distinguish this key from a mechanism that
    /// consults the revision log. See the note in `tests/conformance.rs`.
    retains_retirement_record: bool,
    /// Does `create` allocate an id when the client proposes none? Gates `core/create-server-id`,
    /// which calls `create(None, ..)`.
    create_server_id: bool,
    /// Does `create` accept a client-proposed id? Gates `core/create-client-id`, which calls
    /// `create(Some(id), ..)`.
    create_client_id: bool,
    /// Does `patch` advertise the `if_match` revision guard? Gates `errors/patch-if-rev-mismatch`.
    /// This flag was here before, dead, because that case did not exist; it is back WITH the case,
    /// which is the order the note it replaced asked for.
    patch_if_match: bool,
    delete_if_match: bool,
    /// `put` is the only primitive carrying all three write guards, and the only one taking
    /// `if_none_match` at all.
    put_if_match: bool,
    put_if_none_match: bool,
    put_precondition: bool,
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
            put_if_match: false,
            put_if_none_match: false,
            put_precondition: false,
        }
    }
}

impl CapSet {
    pub fn from_caps(caps: &[PC], scope: &ScopeCapabilities) -> Self {
        let mut s = CapSet::default();
        s.revision_model = scope.revision_model;
        s.id_model = scope.id_model;
        s.retains_retirement_record = scope.retains_retirement_record();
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
                PC::Put(puc) => {
                    s.present.push(CapKind::Put);
                    s.put_if_match = puc.if_match;
                    s.put_if_none_match = puc.if_none_match;
                    s.put_precondition = puc.precondition;
                }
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
                PC::Revisions(_) => s.present.push(CapKind::Revisions),
                PC::Push(_) => s.present.push(CapKind::Push),
                // OPEN enum — an unknown future capability is simply not gated on.
                _ => {}
            }
        }
        s
    }

    pub fn has(&self, k: CapKind) -> bool {
        self.present.contains(&k)
    }

    /// EVERY flag below is reached ONLY through one of these accessors, `gate` included. That is
    /// what makes a dead gate a compiler error rather than a thing someone notices by accident:
    /// delete a gate arm and its accessor goes uncalled, which `dead_code` reports because
    /// `pub(crate)` is not public API.
    pub(crate) fn create_server_id(&self) -> bool {
        self.create_server_id
    }
    pub(crate) fn create_client_id(&self) -> bool {
        self.create_client_id
    }
    pub(crate) fn patch_if_match(&self) -> bool {
        self.patch_if_match
    }
    pub(crate) fn delete_if_match(&self) -> bool {
        self.delete_if_match
    }
    pub(crate) fn put_if_match(&self) -> bool {
        self.put_if_match
    }
    pub(crate) fn put_if_none_match(&self) -> bool {
        self.put_if_none_match
    }
    pub(crate) fn put_precondition(&self) -> bool {
        self.put_precondition
    }
    pub(crate) fn id_model(&self) -> IdModel {
        self.id_model
    }
    pub(crate) fn retains_retirement_record(&self) -> bool {
        self.retains_retirement_record
    }

    // NO `versioned()` accessor. `gate` expresses both revision arms through `unversioned()`
    // (`needs_versioned` skips when unversioned; `needs_unversioned` skips when not), so a positive
    // form would be a second way to ask one question. It EXISTED and was dead, and the compiler
    // reported it the moment these became `pub(crate)` — the THIRD dead item in this file, and the
    // first one the machinery caught instead of a person.

    pub(crate) fn unversioned(&self) -> bool {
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
    /// Families of which the subject must advertise AT LEAST ONE, rather than all.
    ///
    /// WHY AN `any_of` EXISTS AT ALL: one obligation can be reachable through more than one
    /// advertised surface, and `caps` (an AND) then gates a case off a subject that can perfectly
    /// well satisfy it. The changefeed is the first real instance — the wire advertises it as
    /// `pull` while the trait keeps `Changes`, so a protocol-wrapped subject advertises `Pull` and
    /// a Direct one advertises `Changes`, and the SAME feed is readable either way.
    ///
    /// WITHOUT THIS, THE REMAP SILENTLY HALVED COVERAGE. Three behavioural changefeed cases gated
    /// on `[Changes, …]` went from 9 PASS to 3 pass + 6 skip, and the suite still read `0 fail` —
    /// eighteen rows left the exercised register for a reason that was not true of the subjects.
    /// Found by Shelly measuring the combined change before landing it; a green total could not
    /// have shown it, because a case that stops ASKING cannot fail.
    pub any_of: Vec<CapKind>,
    /// Case needs a versioned scope (pinned revs honoured). Skipped on an `Unversioned` subject.
    pub needs_versioned: bool,
    /// Case needs `delete` to advertise the `if_match` revision guard.
    pub needs_delete_if_match: bool,
    /// Case needs `patch` to advertise the `if_match` revision guard.
    pub needs_patch_if_match: bool,
    /// Case needs terminal deletion. Skipped on a scope that frees the id, where the same read is
    /// a 404 rather than a 410.
    ///
    /// GATES ON `IdModel::Permanent`, which is correct — and this comment used to say "the
    /// `Tombstones` capability", a `PrimitiveCapabilities` variant bdp#416 retired in favour of id
    /// permanence alone. The code was right and the prose pointed at a name that no longer exists;
    /// five sibling references in bdp-primitives had the same rot, including the sentence deciding
    /// 410-versus-404. They survived because they were rustdoc intra-doc links resolving to
    /// nothing, and `cargo build` does not check those while `cargo doc` warns by default and
    /// nobody ran it.
    pub needs_tombstones: bool,
    /// Case needs a scope that does NOT keep tombstones (it tests the relaxation itself).
    pub needs_no_tombstones: bool,
    /// Case needs a scope that retains SOME record of a retirement — `versioned` or `permanent` —
    /// so it can distinguish never-existed from already-retired.
    pub needs_retirement_record: bool,
    /// Case needs `create` to ALLOCATE an id — it calls `create(None, ..)`.
    pub needs_create_server_id: bool,
    /// Case needs `create` to accept a CLIENT-PROPOSED id — it calls `create(Some(id), ..)`.
    pub needs_create_client_id: bool,
    /// Case needs `put` to advertise the `if_match` revision guard. fs advertises `put` WITHOUT
    /// it, so this is a real per-subject difference and not a formality.
    pub needs_put_if_match: bool,
    /// Case needs `put` to advertise `if_none_match` — the create-if-absent guard, `put` only.
    pub needs_put_if_none_match: bool,
    /// Case needs `put` to advertise the `precondition` state guard.
    pub needs_put_precondition: bool,
}

impl Requirements {
    pub(crate) fn new(caps: &[CapKind]) -> Self {
        Self { caps: caps.to_vec(), ..Default::default() }
    }
    pub(crate) fn versioned(mut self) -> Self {
        self.needs_versioned = true;
        self
    }
    // NO `unversioned()` BUILDER. It existed and NO CASE EVER CALLED IT — there is no
    // unversioned-specific case to gate, so the flag, its builder and its `gate` arm modelled a
    // requirement nothing asked for. Found by the compiler the moment these became `pub(crate)`:
    // the FOURTH dead item in this file, and the second the machinery caught rather than a person.
    // It comes back WITH such a case, not before one.
    /// Require at least one of `caps` — see [`Requirements::any_of`].
    pub(crate) fn any_of(mut self, caps: &[CapKind]) -> Self {
        self.any_of = caps.to_vec();
        self
    }
    pub(crate) fn delete_if_match(mut self) -> Self {
        self.needs_delete_if_match = true;
        self
    }
    pub(crate) fn patch_if_match(mut self) -> Self {
        self.needs_patch_if_match = true;
        self
    }
    pub(crate) fn put_if_match(mut self) -> Self {
        self.needs_put_if_match = true;
        self
    }
    pub(crate) fn put_if_none_match(mut self) -> Self {
        self.needs_put_if_none_match = true;
        self
    }
    pub(crate) fn put_precondition(mut self) -> Self {
        self.needs_put_precondition = true;
        self
    }
    pub(crate) fn tombstones(mut self) -> Self {
        self.needs_tombstones = true;
        self
    }
    pub(crate) fn no_tombstones(mut self) -> Self {
        self.needs_no_tombstones = true;
        self
    }
    pub(crate) fn retirement_record(mut self) -> Self {
        self.needs_retirement_record = true;
        self
    }
    pub(crate) fn create_server_id(mut self) -> Self {
        self.needs_create_server_id = true;
        self
    }
    pub(crate) fn create_client_id(mut self) -> Self {
        self.needs_create_client_id = true;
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
    // AT LEAST ONE of an alternative set. Empty means "no alternative requirement", so this is a
    // no-op for every case that does not use it.
    if !req.any_of.is_empty() && !req.any_of.iter().any(|k| caps.has(*k)) {
        return Some(format!(
            "unsupported: none of {:?} advertised",
            req.any_of
        ));
    }
    // THE SUITE'S OWN CONTRACT, enforced for `create`'s two halves: "a scope is tested only on what
    // it advertises; unsupported ops are reported as Skip, never Fail." Both `core/create-server-id`
    // and `core/create-client-id` were gated on `[Create, Get]` alone, so a subject advertising
    // `server_allocates_id: false` or `client_proposed_id: false` would have been FAILED on a
    // capability it never claimed. That is the opposite error from a vacuous pass and the worse
    // direction: it rejects a CORRECT implementation rather than missing a wrong one.
    //
    // Invisible here because all three backends advertise BOTH halves — the same diagonal blindness
    // that hides the `unversioned` + `permanent` cell. A green grid could never have surfaced it.
    if req.needs_create_server_id && !caps.create_server_id() {
        return Some("unsupported: create does not advertise server_allocates_id".to_string());
    }
    if req.needs_create_client_id && !caps.create_client_id() {
        return Some("unsupported: create does not advertise client_proposed_id".to_string());
    }
    if req.needs_versioned && caps.unversioned() {
        return Some("relaxed: scope is Unversioned (no revision identity)".to_string());
    }
    if req.needs_delete_if_match && !caps.delete_if_match() {
        return Some("unsupported: delete does not advertise if_match".to_string());
    }
    if req.needs_patch_if_match && !caps.patch_if_match() {
        return Some("unsupported: patch does not advertise if_match".to_string());
    }
    if req.needs_put_if_match && !caps.put_if_match() {
        return Some("unsupported: put does not advertise if_match".to_string());
    }
    if req.needs_put_if_none_match && !caps.put_if_none_match() {
        return Some("unsupported: put does not advertise if_none_match".to_string());
    }
    if req.needs_put_precondition && !caps.put_precondition() {
        return Some("unsupported: put does not advertise precondition".to_string());
    }
    if req.needs_tombstones && caps.id_model() != IdModel::Permanent {
        return Some("relaxed: scope declares idModel: reusable (a delete frees the id)".to_string());
    }
    if req.needs_no_tombstones && caps.id_model() != IdModel::Reusable {
        return Some("n/a: scope declares idModel: permanent (deletion is terminal)".to_string());
    }
    if req.needs_retirement_record && !caps.retains_retirement_record() {
        return Some(
            "relaxed: scope retains no record of a retirement (unversioned + reusable), so it \
             cannot tell never-existed from already-retired"
                .to_string(),
        );
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `CapKind::ALL` really is every family.
    ///
    /// Two halves, and both are needed. A new variant cannot compile without an arm in
    /// `dense_index`, which is the reminder. But a variant could be given an arm and still be left
    /// out of `ALL`, and nothing about that fails to build — so this walks `ALL`, ticks off each
    /// variant's dense index, and insists every slot was reached.
    #[test]
    fn all_lists_every_capkind() {
        let mut seen = [false; CapKind::ALL.len()];
        for k in CapKind::ALL {
            let i = k.dense_index();
            assert!(!seen[i], "{k:?} appears twice in CapKind::ALL");
            seen[i] = true;
        }
        let missing: Vec<usize> = seen.iter().enumerate().filter(|(_, &s)| !s).map(|(i, _)| i).collect();
        assert!(missing.is_empty(), "CapKind::ALL is missing the variants at dense indices {missing:?}");
    }
}
