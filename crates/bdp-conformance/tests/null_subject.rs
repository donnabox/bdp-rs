//! THE VACUITY PROBE — does the harness catch a subject that advertises everything and implements
//! nothing?
//!
//! Connie found (on her own gate, 2026-11-23) that an unimplemented op answers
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
use bdp_conformance::{cases, Outcome, Subject};
use bdp_primitives::*;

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
            PrimitiveCapabilities::Create(CreateCaps { server_allocates_id: true, client_proposed_id: true }),
            PrimitiveCapabilities::Put(PutCaps {
                if_match: true,
                if_none_match: true,
                precondition: true,
                envelope_spill: false,
            }),
            PrimitiveCapabilities::Patch(PatchCaps { if_match: true, precondition: true, envelope_spill: false }),
            PrimitiveCapabilities::Delete(DeleteCaps { if_match: true, precondition: true, envelope_spill: false }),
            PrimitiveCapabilities::Apply(ApplyCaps { max_writes: None, acyclicity: false }),
            PrimitiveCapabilities::Tombstones(TombstonesCaps {}),
        ]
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
    let vacuous: Vec<&str> = subject
        .cases
        .iter()
        .filter(|(_, o)| matches!(o, Outcome::Pass))
        .map(|(id, _)| id.as_str())
        .collect();
    assert!(
        vacuous.is_empty(),
        "these cases PASSED against a subject that implements nothing — each is vacuous and cannot \
         detect a broken backend:\n  {}",
        vacuous.join("\n  ")
    );
}
