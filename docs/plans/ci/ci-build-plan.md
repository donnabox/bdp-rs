---
title: bdp-rs CI — build plan
status: source
owner: constance
plan-of-record: donnabox/bdp-rs#27
updated: 2026-12-04
---

# bdp-rs CI — build plan

`bdp-rs` is the public Rust reference implementation; its trunk is `main`. Until this
plan lands, `main` has **no CI at all** — nothing stops a merge that does not build, a
round-trip that silently drops a field, or a backend that reports "unavailable" and is
read as green.

This plan exists to stand CI up **without papering over the epistemics it is meant to
protect**. The guiding rule: a green check here must *mean* something. The recurring
failure this repo has already hit is a green that says nothing — the `/sys/capabilities`
bare-record defect (same-wire-code peers agreeing on a wrong shape) and the
`495·18·99 → 513·0·99` trap (passes silently flipped to skips at an unchanged fail
count). Every stage below is shaped around catching that class of failure.

The plan is **doc-canonical through landing**, then graduates into the issue graph
(epic `donnabox/bdp-rs#27`). Once shredded, this doc becomes a historical pointer
(`disposition: superseded`), not a parallel source of truth.

## Ruled decisions (2026-12-04)

These are settled and encoded in the workflow and manifest; they are context, not open
questions.

- **A — Cargo.lock committed.** Every `cargo` command runs `--locked`, so CI builds the
  exact dependency graph a contributor did. (`.gitignore` no longer ignores it.)
- **B — no `cargo fmt` gate.** This estate is hand-formatted on purpose; a formatter
  gate would fight that. Revisit for 0.2.4 — `donnabox/bdp-rs#24`.
- **C — clippy advisory.** `cargo clippy` reports but does **not** `-D warnings`, so lint
  noise never blocks a correctness fix. Promote to deny for 0.2.4 — `donnabox/bdp-rs#25`.
- **D — toolchain pinned.** `rust-toolchain.toml` pins `1.97.1`; bumps are deliberate,
  never a surprise CI break. Matches the repo's existing pin discipline (Cargo.lock, the
  spec pin in `scripts/spec-pin`).
- **E — Tier-2 split.** The own-subject nightly cross-check moves to Actions
  (`nightly.yml`, a fresh checkout at the pin). The **foreign-peer** probe stays local
  and private — peers may be confidential — and is scored apart. It is deliberately NOT
  in any public workflow.
- **F — live crates are `default-members`.** `bdp-dolt` and `bdp-terminus` are pre-0.2.2
  spikes that do not compile against 0.2.3. They remain `members` (in-tree, revived in
  0.2.4) but are left out of the default set, so a bare `cargo build/test/clippy` targets
  exactly the live set and no CI command needs `--exclude`. Parity tracked in
  `donnabox/bdp-rs#26`.

## Stages

### ci0 — land the skeleton *(this PR)*

The five-job `ci.yml`, triggered on every PR and on push to `main`:

1. **protocol** — `bdp-protocol` wire tests over real loopback sockets (no services).
   The fast headline signal: a round-trip bug hides here.
2. **build-test** — `cargo build --locked` + `cargo test --locked` over the live set,
   with postgres provisioned.
3. **conformance-grid** — default runner, the full grid
   (Direct/Protocol/Mixed × inmem/fs/postgres, Mixed = the stacked
   client→service→client→service pipeline), the vacuity guard, and an explicit
   **"unavailable ≠ green"** assertion that fails the job if any backend was not exercised.
4. **crosscheck** — served responses validated against the spec's generated JSON Schema
   **at the pin** (`scripts/spec-pin`), via a crate sharing no wire code with what it
   measures; own subjects only; reports the pin→main staleness delta.
5. **clippy** — advisory (Decision C).

- **Entrance:** none (bootstrap).
- **Exit:** all five jobs green on a real Actions run; merged to `main`. CI now runs on
  every PR. *(The workflow has never executed — getting it actually green on Actions is
  the first execution task, not a paper exit.)*

### ci1 — nightly own-subject cross-check live

`nightly.yml` runs the own-subject cross-check on a fresh `main` checkout at the pin,
on schedule (~03:23 America/Los_Angeles) and on dispatch. Foreign-peer probe stays local.

- **Entrance:** ci0 merged.
- **Exit:** first scheduled run green; staleness delta reported as a job output; a
  stale-pin delta is visible rather than silent.

### ci2 — promote the lint/format posture *(target 0.2.4)*

- Promote clippy to `-D warnings` (`donnabox/bdp-rs#25`).
- Decide the `cargo fmt --check` gate (`donnabox/bdp-rs#24`). **Gated on a ruling** — it
  is in tension with the hand-formatted-on-purpose posture (Decision B). Donna rules
  before this lands.

- **Entrance:** ci0 merged; 0.2.4 open.
- **Exit:** clippy denies on `main`; the fmt-gate question is either implemented or
  closed with the ruling recorded.

### ci3 — revive the spikes, un-exclude them *(target 0.2.4)*

Bring `bdp-dolt` and `bdp-terminus` to 0.2.3 parity (`donnabox/bdp-rs#26`), then add them
to `default-members` so bare `cargo` commands and CI exercise them.

- **Entrance:** `donnabox/bdp-rs#26` resolved.
- **Exit:** both spikes build and test under the default set; CI covers the full
  workspace; Decision F's carve-out is retired.

## Ownership & sequencing

- **Owner:** Constance drives execution and owns bdp-rs CI health going forward
  (keep it green, react to failures, extend coverage).
- **Sequencing:** ci0 → ci1 are strictly ordered (ci1 needs the workflow on `main`).
  ci2 and ci3 are independent of each other, both gated on their own rulings/issues, and
  neither blocks ci1.
- **Cross-links:** epic `donnabox/bdp-rs#27` tracks the whole effort; `#24` (fmt),
  `#25` (clippy deny), `#26` (spike parity) hang off it as the ci2/ci3 work items.

## Related

- Methodology mirrors the conformance build plan in `gastownhall/bdp`
  (`docs/plans/conformance/conformance-build-plan.md`): staged milestones with real
  entrance/exit criteria, doc-canonical through ratification, then shredded to a linked
  issue graph.
