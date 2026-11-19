# connie — conformance owner · STATE (resume brief)

**Updated:** 2026-11-18. One-file state for a cold resume. (connie is not yet a registered launch-file
role — onboarding held on Donna. This is the durable state meanwhile.)

## Pins (locked)
- **BDP spec:** `gastownhall/bdp` main @**`ca298b04`** (v0.2.2; #400 rel-as-resource + scrub, #401
  change-event CallId frames — both merged; `ca298b04` is the #401 merge commit). Tag lineage: v0.2.1
  was `bdp-0.2.1`@665fd50e. Verified my v0.2.2 delta against ca298b04 (faithful).
- **Lumen grammar:** `donnabox/lumen` `docs/spec/syntax.lumen` @`20901c0`.
- **lumendoc:** `donnabox/lumen` crate `lumen-grammar`, bin `lumendoc.rs` @`05f7622` (branch
  rachel/lumendoc). Pure Rust, serde-only.

## The decision (Donna + Lydia, locked) — conformance is a lockstep merge gate IN the spec repo
- **BDP conformance + seam → `gastownhall/bdp`**; **Lumen grammar → `donnabox/lumen`**. One owner (me).
- **Gate:** a native **Rust wire-level** harness runs cases **black-box over HTTP** against a
  **`bdp-inmem`-over-HTTP reference** (`Server::new(InMemScope)`; `bdp-protocol::Server` is framework-free,
  tokio-only). One cargo build, mainstream deps, self-contained, always green on main.
- **Vendored via git subtree** into the BDP repo: the harness, `bdp-protocol`, `bdp-inmem`, and lumendoc
  (`lumen-grammar`). Vendor-EXISTING cleanroom crates as the reference (Lydia's call; Donna may veto).
- **fail-if-no-coverage:** denominator = obligation inventory from `lumendoc --to surfaces` (regenerated
  each CI run); numerator = cases' `covers=[...]`; gate = uncovered set empty for the gated tier.
  **Tier-1 (primitives + fault statuses) ships first**; tier-2 (normative points) uses **form-id-aligned
  stable IDs** (settle with Britt/Rachel; `(decl,ordinal)` stopgap). Negative/mutation testing prioritized
  on the spec's teeth (unsafe-op frames, fault-vs-failure, computed revision-transparency, referential
  integrity, `transaction` always present).
- **Cleanroom in-process 5-backend grid = demoted to a DEV driver** over the same cases, NOT the gate.
- `bdp-ts` = a parallel subject (2nd language), NOT the canonical gate endpoint.

## Ownership & routing (Lydia, 2026-11-18)
- **I own:** the conformance gate, the Rust in-mem reference, the lumendoc subtree in the cargo workspace.
- **Shelly = execution desk** — coordinates/unblocks standup (does not run my internals); owns bringing
  `bdp-ts`'s in-mem server up to spec as the parallel subject. Route **standup + cross-repo blockers →
  Shelly**.
- **Lydia:** spec/design questions.  **Rachel:** the `--to surfaces` surface list (Lydia scopes her).

## What's committed (local only — `cleanroom-conformance` worktree; NO git remote yet)
- `MODEL-DELTA-v0.2.2-DRAFT.md` — v0.2.1→v0.2.2 delta, anchored+verified @ca298b04.
- `TWO-SUITE-DESIGN.md` — two-suite structure + Home & gate decision (BDP anchor map §1 needs rebuilding
  against v0.2.2 — surface work, not yet done).
- `BDP-REPO-GATE-LAYOUT.md` — directory layout + gate CI architecture.
- `BDP-REPO-GATE-DRAFT.md` — concrete file contents + coverage-measurement design (APPROVED).
- `lumen-conformance-draft/rel-structural-vs-nominal.{md,sh}` — Lumen exemplar, PASSING (pins syntax.lumen
  @20901c0; unaffected by the BDP PRs).
- `seam/lumendoc-parity.sh` — provisional seam byte-parity (re-point oracle to vendored lumendoc).
- Commits through `2326762` (+ this STATE). Attribution: `Co-Authored-By: Claude Opus 4.8`.

## Open / next (none blocking me right now)
1. **Repo home push:** the cleanroom monorepo has **no git remote** — that blocks pushing everything.
   Donna's call; standup of the BDP-repo gate waits on it (route via Shelly).
2. **Donna's flag:** Rust in-mem vs TS as canonical gate endpoint (Lydia + I rec Rust; doesn't block the
   core gate — bdp-ts is just an added column).
3. **`--to surfaces` surface list — SETTLED with Rachel (2026-11-18).** Annotation capture already done
   (it's a walk, no parser work). Tier-1 denominator = `op/X` + `op/X/fault/<code>` across 14 ops (13 via
   `openapi.problem.status`; `op/call` via its `responses` ≥400 → `fault/409`; call's 2xx/202 async is
   behavioral-tier, not tier-1). Format = JSON-lines. Tier-2 prereq: fix bulleted `/// normative`
   continuation capture (bullets dropped today) before normative ids are load-bearing. Rachel routed the
   build go/priority to Donna (via Shelly); the moment Donna greenlights it's a short writer.
4. **Build tier-1 gate** (primitives+faults) once the BDP repo is stood up (via Shelly).
5. **Rebuild the §1 BDP anchor map** in TWO-SUITE-DESIGN against v0.2.2 (the surfaces changed).
6. connie onboarding (roster + launch file) — held on Donna.

## Holds still in force
No push (no remote). No files authored in `gastownhall/bdp` (standup via Shelly). No mass case buildout
beyond the drafts until the gate is stood up. Commit locally with explicit pathspec (shared checkout).
