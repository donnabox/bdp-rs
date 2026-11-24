//! A target whose only job is to make the `full-grid` GATE VISIBLE IN THE OUTPUT.
//!
//! ## The hole this closes
//!
//! `tests/conformance.rs` carries `#![cfg(feature = "full-grid")]` as a FILE-level attribute, so
//! without that feature the whole target compiles away and cargo reports:
//!
//! ```text
//! test result: ok. 0 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out
//! ```
//!
//! `ok`, from a target that measured nothing. Anyone who runs
//! `cargo test -p bdp-conformance --test conformance` without the feature — the obvious command,
//! and the one a reader reaches for after seeing the target's name — gets a green that is about
//! nothing at all. The gate is deliberate (the wire transport and fs are optional dependencies, so
//! the default build stays dependency-light), but its CONSEQUENCE was silent, and a silent
//! consequence is indistinguishable from a passing one.
//!
//! This is the suite's own vacuity hazard one level up. `tests/null_subject.rs` exists to stop a
//! SUBJECT that implements nothing from passing. This file exists to stop a TARGET that measures
//! nothing from reporting `ok` without saying so. Found by Shelly, 2026-11-24, while stamping her
//! counts with the feature set.
//!
//! ## What it does NOT claim
//!
//! It does not claim the default configuration measures nothing. It measures plenty:
//! `tests/inmem_pg.rs` is the purpose-built default runner and drives the same shared case suite
//! over inmem and postgres on the Direct transport. So a bare `cargo test -p bdp-conformance` does
//! produce a real grid — from that target, two subjects, not from the gated one. The hazard is
//! specific to naming the gated target explicitly, which is narrower than "the default run is
//! vacuous" and worth stating precisely, because the broader version would be an argument for
//! ungating `conformance.rs` and that would be wrong.
//!
//! ## Why a pair rather than one test
//!
//! Exactly one of these two compiles in any configuration, and the TEST NAME is the message — it
//! appears in cargo's output without `--nocapture`, which a printed line does not. A single test
//! that only appeared in the default build would make the gated case silent again in the other
//! direction, which is the same failure mirrored. Both directions, like every other both-ways
//! assertion in this crate.

/// THE CHECK THAT KEEPS THE PAIR BELOW HONEST, and it is here because the pair alone is not.
///
/// The two tests below report the configuration BY CONVENTION: each mirrors a `#![cfg]` attribute
/// written in another file, and nothing made the mirror true. So the plausible regression is not
/// that they stop firing — a red-green shows they fire — but that the attribute in
/// `tests/conformance.rs` is removed or renamed while these two go on asserting it. Then the
/// default build would print "the main grid target is not built" about a target that WAS built, and
/// the output would be confidently wrong in the opposite direction to the hole this file closes.
///
/// So the claim is checked against the source text rather than assumed. If the gate moves, this
/// fails and names the file to update, instead of the pair quietly lying.
///
/// Matching source text is brittle to reformatting, and that is the acceptable direction: a
/// reformat makes this fail loudly, where the alternative is a mirror that silently stops
/// corresponding to anything.
#[test]
fn the_main_grid_target_is_still_file_gated_behind_full_grid() {
    let src = include_str!("conformance.rs");
    assert!(
        src.contains(r#"#![cfg(feature = "full-grid")]"#),
        "`tests/conformance.rs` no longer carries the file-level `full-grid` gate. The two \
         configuration-reporting tests in this file mirror that attribute and are now WRONG — \
         update or delete them together with whatever replaced the gate."
    );
}

/// Reports, by its name, that the main grid target is NOT built in this configuration.
///
/// Passes rather than fails on purpose: the dependency-light default build is a supported
/// configuration, not a broken one. What was missing was a line in the output saying so.
#[cfg(not(feature = "full-grid"))]
#[test]
fn the_main_grid_target_is_not_built_without_the_full_grid_feature() {
    eprintln!(
        "`tests/conformance.rs` is gated behind `full-grid` and did not run. For the full \
         transport matrix: cargo test -p bdp-conformance --features full-grid. The default \
         grid in this configuration comes from `--test inmem_pg` (inmem + postgres, Direct)."
    );
}

/// The complement: reports, by its name, that the main grid target IS built here.
#[cfg(feature = "full-grid")]
#[test]
fn the_main_grid_target_is_built_because_full_grid_is_enabled() {}
