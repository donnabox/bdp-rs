//! THE VACUITY PROBE — does the harness catch a subject that advertises everything and implements
//! nothing?
//!
//! It was found (on a separate gate, 2026-11-23) that an unimplemented op answers
//! `Ok(not_implemented)`, so a naively written case can PASS against a subject implementing nothing.
//! That is a claim about the harness, not about any backend, and it bears directly on what this
//! suite's headline number means: "297 pass" is worthless if a pass can be vacuous.
//!
//! So this test asserts the harness's own soundness rather than a scope's conformance. `NullScope`
//! advertises the full primitive set and implements NONE of it — every method falls through to the
//! trait's default, which is exactly `Ok(not_implemented)`. A sound harness must report that as
//! Fail. If this test ever goes green by the suite reporting NullScope clean, the suite has stopped
//! measuring anything.

use bdp_conformance::report::Report;
use bdp_conformance::transport::run_direct;
#[cfg(feature = "full-grid")]
use bdp_conformance::transport::run_protocol;
use bdp_conformance::{cases, Outcome, Subject};
use bdp_primitives::*;

// A THIRD CATEGORY THE VACUITY RULE DID NOT CONTEMPLATE: a case that checks the subject's
// own DECLARATIONS against each other, exercising no behaviour at all.
//
// The rule here is "a pass against a do-nothing subject is vacuous, because it cannot
// detect a broken backend". That holds for every case asserting BEHAVIOUR, which until now
// was all of them. A declaration-consistency case has no behaviour to be absent: it reads
// two capability records and requires them to agree, and it WILL catch a broken backend --
// one whose records disagree -- while legitimately passing here, because the null subject's
// own declarations happen to be consistent.
//
// AN ALLOWLIST IS HOW A VACUITY PROBE GETS DEFEATED, so this one is asserted in BOTH
// directions: an unlisted pass fails as vacuous, AND a listed case that stops passing fails
// too, because that means it is no longer declaration-only and the entry now covers
// something it was not granted.
const DECLARATION_ONLY: &[&str] = &[
    // Reads `ScopeCapabilities::revision_model` against the advertised
    // `PrimitiveCapabilities`, requiring that an unversioned scope not advertise
    // `Revisions`. rc1 offers that primitive only on a versioned scope, and the constraint
    // spans a per-primitive capability and a scope-wide trait -- two records, so no type in
    // either crate can hold it, which is why it is a case. Ungated on purpose: gating it on
    // `Revisions` would skip exactly the subjects it exists to check.
    "revision/revisions-advertisement-agrees-with-revision-model",
];

/// Advertises everything, implements nothing. Every `BdpScope` method is left to its default.
struct NullScope;

impl BdpScope for NullScope {
    fn capabilities(&self) -> Vec<PrimitiveCapabilities> {
        use ConditionKind::*;
        vec![
            PrimitiveCapabilities::Get(GetCaps { selector: false }),
            PrimitiveCapabilities::Resolve(ResolveCaps { selector: false, max_batch: None }),
            PrimitiveCapabilities::List(ListCaps {
                conditions: vec![Compare, Matches, Has, Missing, IsType],
                selector: false,
                sort: false,
                max_limit: None,
            }),
            PrimitiveCapabilities::Changes(ChangesCaps::default()),
            PrimitiveCapabilities::Create(CreateCaps { server_allocates_id: true, client_proposed_id: true, idempotency_key: false }),
            PrimitiveCapabilities::Put(PutCaps {
                if_match: true,
                if_none_match: true,
                precondition: true,
                revive: true,
            }),
            PrimitiveCapabilities::Patch(PatchCaps { if_match: true, precondition: true }),
            PrimitiveCapabilities::Delete(DeleteCaps { if_match: true, precondition: true }),
            PrimitiveCapabilities::Apply(ApplyCaps { max_writes: None, acyclicity: false }),
        ]
    }
    /// Declares the strongest models it can, so nothing is skipped for a model reason and every
    /// case that could run, does — the point being to see which survive a scope that does nothing.
    fn scope_capabilities(&self) -> ScopeCapabilities {
        ScopeCapabilities {
            storage_classes: vec![StorageClass::Durable],
            revision_model: RevisionModel::Versioned,
            id_model: IdModel::Permanent,
            aliases: None,
            body_form_spill: false,
        }
    }

    /// `get` is the trait's one REQUIRED method, so it cannot be left to a default — it answers the
    /// not-implemented signal explicitly, which is exactly what an advertised-but-unimplemented
    /// `get` returns. Every other primitive is deliberately omitted and falls through to the
    /// default, which is the same signal.
    async fn get(
        &self,
        _r: &ResourceId,
        _selector: Option<&Selector>,
    ) -> Result<BdpResult<Resource>, BdpError> {
        Ok(BdpResult::not_implemented())
    }
}

#[tokio::test]
async fn the_harness_fails_a_subject_that_advertises_everything_and_implements_nothing() {
    let suite = cases::all();
    let s = NullScope;
    let mut report = Report::default();
    report.subjects.push(run_direct("null · direct", &s as &dyn Subject, &suite).await);
    eprintln!("\n{}", report.render());

    let subject = &report.subjects[0];

    // 1) The advertised-implies-implemented checks must catch it. This is the harness's first line.
    let cap_fails = subject.cap_checks.iter().filter(|(_, o)| o.is_fail()).count();
    assert!(
        cap_fails > 0,
        "a subject advertising every primitive and implementing none must FAIL the \
         advertised-implies-implemented checks; got none"
    );

    // 2) No case may report Pass. A pass here is a VACUOUS pass — the case asserted nothing about a
    //    subject that did nothing — and each one is a case that cannot detect a broken backend.
    let passed: Vec<&str> = subject
        .cases
        .iter()
        .filter(|(_, o)| matches!(o, Outcome::Pass))
        .map(|(id, _)| id.as_str())
        .collect();
    let vacuous: Vec<&str> =
        passed.iter().copied().filter(|id| !DECLARATION_ONLY.contains(id)).collect();
    // THE OTHER DIRECTION, which keeps the allowlist from becoming a silencer: a case granted
    // declaration-only status must actually BE passing here. If it stops, it has started
    // exercising behaviour and the exemption no longer applies.
    for id in DECLARATION_ONLY {
        assert!(
            passed.contains(id),
            "{id} is listed DECLARATION_ONLY but did not pass against the null subject. \
             Either it now exercises behaviour -- remove the exemption, it no longer needs one \
             -- or it is broken. The exemption is not a blanket."
        );
    }
    assert!(
        vacuous.is_empty(),
        "these cases PASSED against a subject that implements nothing — each is vacuous and cannot \
         detect a broken backend:\n  {}",
        vacuous.join("\n  ")
    );
}

/// FEATURE-GATED, because `run_protocol` is. Without this gate the whole test target failed to
/// COMPILE under default features, so `cargo test --workspace` never built it — and the vacuity
/// probe, whose entire job is to keep the headline number honest, was reachable only by someone who
/// already knew to pass `--features full-grid`. A soundness check you have to know a flag to run is
/// one that silently stops running.
#[cfg(feature = "full-grid")]
#[tokio::test]
async fn over_the_wire_a_null_scope_exposes_which_rows_the_server_answers() {
    // That finding, applied to this probe rather than taken on trust: a `NullScope` nulls the
    // SCOPE, not the whole subject. Over the Protocol transport there is a `Server` in front of it,
    // and the Server IS implemented — so any case whose assertion is satisfied by Server-level
    // behaviour (route parsing, media-type checks, parameter validation) passes without the scope
    // being called at all. Those passes are NOT vacuous; they are scope-INDEPENDENT.
    //
    // The Direct probe above cannot see this class, because Direct has no Server. That is a blind
    // spot in the probe, not a property of the suite, and this test is what makes the distinction
    // observable instead of assumed.
    let suite = cases::all();
    let mut report = Report::default();
    report.subjects.push(run_protocol("null · protocol", NullScope, &suite).await);
    eprintln!("\n{}", report.render());

    let subject = &report.subjects[0];
    let scope_independent: Vec<&str> = subject
        .cases
        .iter()
        .filter(|(_, o)| matches!(o, Outcome::Pass))
        .map(|(id, _)| id.as_str())
        .collect();

    // The assertion is deliberately NOT "nothing passes" — that premise is too strong over the wire
    // and widening it later to make a red go away would be the same weaker-property error this file
    // exists to catch. Instead: record WHICH rows are scope-independent, and require that each one
    // is genuinely answerable without a scope. An entry appearing here is a finding to explain, not
    // a failure to suppress.
    //
    // THE SET IS EMPTY TODAY, and the reason is a property worth keeping rather than a coincidence:
    //   * the Server answers an unimplemented scope with `501`, and `RemoteScope` maps `501` back to
    //     the `not_implemented` SIGNAL rather than to a value or a transport error. So null-ness
    //     survives the round trip, and a case that would fail Direct also fails over the wire. The
    //     binding does not mask an unimplemented scope, which is exactly what it should not do.
    //   * this suite's cases are all TRAIT-level behaviours. The wire-level rejections that would be
    //     scope-independent — a wrong patch media type (415), an unknown action past the `/-/` fence
    //     (404), a malformed guard (400) — are asserted in `bdp-protocol/tests/roundtrip.rs`, where
    //     the Server is the subject under test and answering without a scope is the point.
    // So the class exists in this workspace; it just does not live in this suite. If a wire-level
    // case is ever added HERE, it belongs in the list below with that reasoning attached.
    // Reuses DECLARATION_ONLY: over the wire a declaration-consistency case passes for the
    // SAME reason it does in-process -- it reads records and exercises nothing -- so a second
    // list would be two names for one category and would drift. The dichotomy above
    // (server-answered vs vacuous) still stands for genuinely wire-answered cases, of which
    // this suite has none.
    const SCOPE_INDEPENDENT: &[&str] = DECLARATION_ONLY;
    for id in &scope_independent {
        assert!(
            SCOPE_INDEPENDENT.contains(id),
            "case {id} passed against a null scope over the wire. Either it is answered entirely by \
             the Server (route parsing, media type, parameter validation) — in which case add it to \
             SCOPE_INDEPENDENT and say why — or it is a VACUOUS pass and the case needs to assert \
             something the scope must actually do."
        );
    }
    // The converse, so the list cannot rot: an entry that stops being scope-independent is caught
    // rather than silently masking a case that now needs a scope.
    for id in SCOPE_INDEPENDENT {
        assert!(
            scope_independent.contains(id),
            "{id} is listed as scope-independent but did NOT pass against a null scope — it now \
             depends on the scope, so the listing is masking whatever it really asserts"
        );
    }
    eprintln!(
        "scope-independent rows over the wire: {} ({:?})",
        scope_independent.len(),
        scope_independent
    );
}
