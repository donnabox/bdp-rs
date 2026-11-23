# connie — conformance owner · STATE (resume brief)

**Updated:** 2026-11-19. One-file state for a cold resume. (connie is not yet a registered launch-file
role — onboarding held on Donna. This is the durable state meanwhile.)

## Pins (locked)
- **BDP spec:** **v0.2.3 @`aa439827`** — the `#405` MERGE commit (merged 2026-11-23T10:42:32Z; I verified
  it is both `merge_commit_sha` and the tip of `main`, not taken on relay). SUPERSEDES v0.2.2 @`ca298b04`
  (the #401 merge; now frozen history). Tag lineage: v0.2.1 = `bdp-0.2.1`@665fd50e.
  **The gate no longer vendors a snapshot — `denominator()` `include_str!`s
  `specs/generated/openapi/core.openapi.json` LIVE** (Donna's F1 ruling: the gate TRACKS the generated
  artifacts, one source of truth). That is what makes it lockstep: a spec surface change moves the
  denominator and the 52-row unit test tripwires so the delta gets reviewed, where a frozen copy would
  silently stop catching spec changes. Verified the merged catalog is byte-identical (sha256 `8eca709d…`)
  to the draft copy the gate was built against, so the surface is unchanged by the merge (13 ops / 52 rows
  still assert, coverage holds at 16/52); and verified the dependency is real — removing the artifact fails
  the build loudly. Landed in #404 @`29baf50e`, which also merged `origin/main` into the branch (biome.json
  conflict resolved by keeping BOTH `!!specs/generated` and `!!conformance/**`).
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

## SHIPPED (2026-11-19) — first PR up
**gastownhall/bdp#404** `connie/conformance-scaffold`: the pin-agnostic gate scaffold (reference endpoint
+ liveness test), the 4 reference crates vendored under `conformance/vendor/`, green locally (build + 1
test, 0 warnings), CI running. **Go-to-push GRANTED by Donna ("Yes, push it").** Vendor-vs-purpose-built
flagged in the PR body for review. CI 10/10 green, MERGEABLE/CLEAN.
**Session rooting SETTLED (Donna, 2026-11-20): native bdp worktree.** Durable worktree now at
`/Users/dbox/repos/bdp-conformance` (branch `connie/conformance-scaffold`, origin gastownhall/bdp) — moved
out of scratchpad via `git worktree move`, off bdp-spec-mat's gitdir, added as a session folder. **Auto-fix
ON for #404.** CASES gate (b) now CLEARED — emitter built @1254a70, denominator confirmed =13. Clear to
build tier-1 directly into this worktree (new `connie/conformance-*` branch → PR into main).
**TIER-1 GATE BUILT (Donna greenlit 2026-11-23) — pushed to #404 (commit 231e2b24).** New `gate` crate in
the bdp worktree: `bdp_gate::denominator()` parses the vendored pinned v0.2.3 OpenAPI → the 52-row surface
(13 ops + 39 ≥400 faults; asserts 13 ops & 52 rows). `gate/tests/gate.rs` runs wire-level cases black-box
over HTTP vs InMemScope. Green, 0 warnings; CI runs `cargo test -p bdp-gate`. `fail-if-no-coverage` gated by
`BDP_GATE_STRICT` (non-blocking while filling). Pin = v0.2.3 #405 @7aaecec2 (RE-PIN to #405 merge commit).
- **Increment 1 (commit 231e2b24): 7/52.** Increment 2 (commit 2693ba01): **16/52**, three case families —
  typed happy-path (op create/get/put/patch/delete), typed semantic faults (create/409, get/404, get/410,
  patch/404, patch/412, delete/412), and RAW-HTTP protocol faults via `bdp_protocol::http::send`
  (get/400, create/400, put/400, delete/400, patch/422; the Server's wire validation the typed client
  can't reach).
- **DECISION POINT to push past ~16/52 (for Donna/Lydia):** ~20 of the remaining 36 rows need the reference
  to route/implement 8 more primitives (list, export, import, pull, push, call, cancel, revisions) — the
  Server leaves them "unmapped in the spike" (501) and RemoteScope has no client method. That means FORKING
  the vendored crates (reopens vendor-vs-purpose-built) OR improving upstream bdp-protocol/bdp-inmem +
  re-vendoring (backend lane). The other ~16 are faults on routed ops needing more raw-HTTP probes
  (406/415/other 409s) or not producible (InMemScope `delete` is idempotent → no delete/404).
- Also mine: the 52-vs-51 denominator diff (attribute to 0.2.3 deltas).

## Branch / remote (SETTLED with Lydia, 2026-11-19)
Donna: "your work goes into the bdp repo; work with Lydia on the branch/remote system. Simpler is better."
- Home = `gastownhall/bdp` (locked). My work targets it DIRECTLY — the local cleanroom monorepo demotes to
  dev scratch (nothing normative lives only there).
- **Backup remote (Donna greenlit, 2026-11-20):** the shared cleanroom now has `origin` →
  `donnabox/bdp-rs` (PRIVATE — the Rust impl / cleanroom backup + dev-driver home; Shelly created it and
  pushed all cleanroom branches). Top up with `git push origin cleanroom-conformance`. BACKUP/dev ONLY —
  the canonical tier-1 gate still targets `gastownhall/bdp`; the two are fully decoupled. HEAD is already
  backed up through this session's STATE commits.
- Branch convention (Lydia): `<agent>/<topic>`, pushed as in-repo feature branches (whole fleet pushes
  directly, not fork-and-PR), PR'd into `main`. Mine = `connie/conformance-*`. **NO long-lived branch**
  (drifts, fights the gate) — short-lived branches → PRs; gate becomes a required check on `main` once
  green on the single-resource core.
- I open a normal PR with the empty `conformance/` cargo workspace + CI job. Lydia's rec: conformance is my
  lane, not Shelly's standup — but whether first-author-into-bdp routes through standup is Donna/standup's
  norm to confirm.

## Blocked on Donna (direct go needed — a peer CANNOT lift these; no permission laundering)
1. **Go-to-push / first-author-into-bdp.** Donna's message settles the *scheme*; I still need her direct
   "push it" before the first file lands in gastownhall/bdp. Lydia confirmed she can't grant this.
2. **`packages/conformance` (existing TS suite, 93 files) — coexist / supersede / reuse?** Sprint-1 TS
   suite: catalogs + fixtures + matrices (JSON, language-neutral) + src/*.ts http-executor. My root-level
   Rust `conformance/` won't path-collide, but must NOT silently shadow it. OPTION worth raising: the JSON
   catalogs/fixtures could be the SHARED case corpus my Rust harness consumes (don't rebuild cases), Rust +
   TS as two runners over one corpus — makes supersede-vs-coexist moot. Donna rules direction.
   **PARTIAL RULING (Donna, 2026-11-23): the TS read-cohort / bd-baseline apparatus is KEPT AS FROZEN
   EVIDENCE — NOT retired.** Context: Lydia's #405 folds in the real-Beads bridge retirement (deletes
   `packages/adapter-bd`, `apps/bdpbd`, the `Full Vitest / realbd` lane) — producer-only; she does NOT
   touch `packages/conformance/`. I confirmed #404 has ZERO dependency on bdpbd / adapter-bd / the realbd
   lane / read-cohort fixtures / bd-baseline, and needs no regeneration capability. So: fixtures,
   `cohort-verification.ts` and the cohort tests STAY and keep passing on captured evidence; the `bdpbd`
   cohort becomes frozen historical evidence (no longer regenerable). `scripts/generate-read-cohort.mts`
   and `scripts/bd-baseline.mjs` go vestigial but are NOT to be cut — "keep as frozen" means the apparatus
   stays; any dead-code hygiene on those two is a separate, later ask. **#404 does NOT subsume or retire
   this apparatus** (wire-level surface coverage ≠ sha-256 baseline bound to a real bd executable), and its
   landing must not be read as settling it. The BROADER corpus disposition (shared case corpus / two
   runners) is still open.
   **HARD CONSTRAINT (Lydia, 2026-11-23): A SEALED COHORT PINS DOCUMENT PATHS — frozen evidence CANNOT be
   repointed.** She tried repointing `read-bdpbd-v1.json`'s `oracles["numeric-model"].declaration.source`
   to the preserved history copy; `evidence:verify` failed with "current fixture bytes drift for 'bdpbd':
   re-seal required" (exit 1; CI tolerates only exit 2). There is NO verify-only re-seal path — re-sealing
   runs `scripts/generate-read-cohort.mts`, which spawns the now-retired `apps/bdpbd`, so the seal is
   re-creatable only by a producer that no longer exists. She reverted the fixture to byte-identical sealed
   form and left the path pinned at the retired README (prose preserved at `docs/history/adapter-bd.md`).
   **CONSEQUENCE FOR THE RE-KEY: any sealed v0/v0.1 cohort is frozen in place; if a re-key needs a cited
   path to MOVE, that cohort must be SUPERSEDED by a fresh seal from the wire-level gate — never edited.**
   Lydia also DID touch `packages/conformance/` (correcting her earlier "won't"), 4 mechanical files:
   `src/spec-layout.test.ts` (dropped the deleted `specs/types/issue/issue.md` from the doc list),
   `src/current-catalog.test.ts` + `catalog/current/issue-package-v1.json` (repointed 15 IT citations to the
   recovered `docs/history/issue-type-v1.md`), and `matrices/README.md` (link → `docs/history/adapter-bd.md`).
   **I VERIFIED INDEPENDENTLY at `f331dc71`: all 17 catalog citations resolve — 15/15 verbatim + anchors
   against the history doc, 2/2 against `specs/types/issue/callables.md` (which still exists, 556 KB).**
   `scripts/generate-read-cohort.mts` + the bdpbd half of `scripts/e2e-ready.mjs` still name the retired app
   but are non-gating and, per Donna's keep-as-frozen ruling, **STAY — NOT cut with #404.**
3. **Live spec pin — ca298b04 vs `spec/core-v0.2`@b02a24c2.** The spec checkout sits on branch
   `spec/core-v0.2` @ b02a24c2, DIVERGED from anchor ca298b04 (NOT an ancestor), rewriting core.lumen HARD
   (−356/+131: "decoder-ring scope, §1.4/1.5 reorder, fault model, bodySchema, retire old core.md"). Very
   likely the "vast simplification / one endpoint all green" Donna flagged. If so, the gate re-anchors to
   spec/core-v0.2's model once MERGED (pin merged commits, not draft tips); MODEL-DELTA + anchor map
   re-point. **HOLD building until the live pin is ruled (asked Lydia).**

## Confirmed this session (2026-11-19)
- lumendoc pin `05f7622` = current tip of `rachel/lumendoc` (verified). Reasonable vendor pin.
- **Pin ruling (Lydia, remote-verified) = `ca298b04`.** `b02a24c2`/`spec/core-v0.2` is ORPHANED local
  WIP in the bdp-spec-mat checkout — NOT on the remote (branch 404, commit 422; predates the merged pin,
  never merged while 4 later PRs did). The "divergence" I flagged was a stale local checkout, not a
  repo-level rewrite. Caveat CLEARED (Donna via Lydia, 2026-11-19): pin is STABLE, no rewrite, no further core
  simplification queued. Case content now gated ONLY on (b) Rachel's `--to surfaces` emitter greenlight;
  push into bdp still gated on Donna's direct go.
- **Scaffold BUILT + PROVEN (pin-agnostic, LOCAL scratch, NOT pushed):** `conformance/` gate workspace
  (its own cargo workspace, not a cleanroom root member) → `reference/` = `bdp-ref` bin. Compiles clean
  (0 warnings, 5.7s), serves `InMemScope` over HTTP; `GET /:capabilities` → HTTP 200 (the endpoint
  `RemoteScope::connect` fetches) returning get/resolve/create/put/patch/delete/apply/export/import/
  changes/list. "One green endpoint" validated. Reuses existing crates: `RemoteScope` (HTTP client, impl
  BdpScope) is in `crates/bdp-protocol/src/client.rs`; `Server`/`InMemScope` as designed. The existing
  `crates/bdp-conformance` is ALREADY the library/runner split — but pinned to an OLD spec (`b555931c`,
  pre-0.2.2); reuse its mechanism, re-derive cases at ca298b04.
- **End-to-end liveness test PASSES** (`conformance/reference/tests/liveness.rs`): RemoteScope ⇄ Server
  over loopback HTTP, create→get round-trip, 1 passed. KEY FINDING: the gate's harness wiring ALREADY
  exists as `bdp-conformance::transport::run_protocol` (spins a `Server`, connects a `RemoteScope`, runs
  cases over HTTP) — so the Rust gate = `run_protocol` over RE-DERIVED cases, runnable IN-PROCESS via
  `cargo test` (simpler than a separate bdp-ref process; "simpler is better"). The standalone `bdp-ref`
  bin keeps the cross-language / manual-process role (and the bdp-ts subject). Skeleton is green + mergeable.

## Lessons / gotchas
- **cargo is NOT on PATH** in the non-interactive shell (`~/.cargo/bin` empty). Toolchains are at
  `~/.rustup/toolchains/*/bin/cargo`. Build with:
  `export PATH="$HOME/.rustup/toolchains/stable-aarch64-apple-darwin/bin:$PATH"` (rustup proxy is at
  `/opt/homebrew/bin/rustup`).
- **Never `cargo … | tee log` then read `$pipestatus[1]`** — that's tee's exit (0) and masks a cargo
  failure. Redirect `> log 2>&1` and trust the real exit code / task notification.
- **`mv file.bak file` DEFEATS cargo's staleness check — a "restored" tree can still test as the
  mutated one.** After `sed -i.bak`, restoring with `mv` carries the ORIGINAL older mtime back, so cargo
  sees nothing newer, skips the rebuild ("Finished in 0.02s", same binary hash) and re-runs the STALE
  binary. Caught it when a reverted file still failed while `grep` proved the source was correct. Always
  `touch` the file after an mv-restore — and read the binary hash / compile line, not just the test
  result. The same trap would make a mutation test look like a real regression (or hide one).
- Build in `conformance/` writes `conformance/target/` — do NOT `git add` it; commit authored files by
  explicit pathspec only (shared checkout).
- **gastownhall/bdp runs Biome over `**` (repo-wide `implementation` check).** Any vendored JSON added to
  the repo (e.g. `conformance/gate/spec/*.openapi.json`) will FAIL the format check (it wants collapsed
  arrays) unless excluded. `conformance/` is excluded via `biome.json` `files.includes` `"!!conformance/**"`
  (commit b41db03a), mirroring their pinned-artifact exclusion `!!docs/design/evidence/read-cohort/*.json`.
  Keep that exclusion when adding more vendored artifacts. After it, **#404 is 10/10 green + MERGEABLE/CLEAN**
  (gate, implementation, verify, 5× Full Vitest, changes, specification). **Re-confirmed after merging
  `origin/main` (head `29baf50e`, 2026-11-23): 9/9 `success`, `mergeStateStatus: CLEAN`.**
- **A stale Auto-fix conflict event is a real failure mode.** Auto-fix reported "merge conflicts with base
  main" for head `b41db03a` — the head BEFORE my merge commit `fba3dda9`. Verify before re-merging: a
  redundant merge on an already-clean branch is the wrong move. The three cheap checks are
  `gh pr view <n> --json headRefOid,mergeable` (does the event's head match the PR's?), and
  `git merge-base --is-ancestor origin/main HEAD` (is base already in?). `UNSTABLE` means pending checks,
  NOT conflicts — only `DIRTY` means conflicts.
- **The cleanroom's top-level `conformance/` scaffold was DELETED (Donna, 2026-11-23).** It was the
  pre-push local scaffold (Cargo.toml + README + `reference/` only — no `gate/`, no `vendor/`), strictly
  behind the canonical copy and a divergence hazard. Its `reference/src/main.rs` and `tests/liveness.rs`
  were byte-identical to the canonical ones, so nothing was lost. **CANONICAL HOME = `gastownhall/bdp`
  `conformance/` (worktree `/Users/dbox/repos/bdp-conformance`, PR #404).** Do NOT recreate a
  `conformance/` in the cleanroom — nothing normative lives only there. (Design docs in
  `BDP-REPO-GATE-DRAFT.md` that reference `conformance/…` describe the BDP-repo layout, which is correct.)
- **CI GREEN CAN BE HOLLOW (Lydia, 2026-11-23): gastownhall/bdp's `changes` classifier gates
  `implementation` and `regression` on `editorial != 'true'`.** A docs-only (editorial) commit pushed ON TOP
  of a code change makes those lanes **SKIP**, so a PR can show green without the implementation suite ever
  running on the final tree. Before reading green as proof, confirm each check's `conclusion` is `success`
  (NOT `skipped`) AND that it has a real duration:
  `gh api repos/gastownhall/bdp/commits/<sha>/check-runs --jq '.check_runs[] | "\(.name) \(.conclusion) \(.started_at) \(.completed_at)"'`.
  **VERIFIED for #404 @`b41db03a`:** implementation = success, 09:43:49→09:47:06 (3m17s real run), all 5
  Vitest lanes 2–6 min each → that green is genuine; `biome.json` was NOT classified editorial. Keep this
  in mind for any future docs-only follow-up commit on a conformance PR.

## Still open (non-blocking)
- Donna's flag: Rust in-mem vs TS as canonical gate endpoint (Lydia + I rec Rust; bdp-ts a parallel column).
- `--to surfaces` emitter — BUILT & PUSHED by Rachel (`rachel/lumendoc` @`1254a70`, donnabox/lumen). Regen
  (CI-friendly, reads FROM spec): `lumendoc specs/src/core/core.lumen --to surfaces`. Rows = JSON-lines, one
  `{id,kind,decl,span}` each. Rachel: 51 rows across 13 ops @ca298b04, byte-identical to an independent
  Python oracle. DENOMINATOR = **13** ops (tier-1 kinds 1 `op` + 2 `op-fault`), CONFIRMED against the pin by
  me (2026-11-20): `git show ca298b04:specs/src/core/core.lumen | grep 'kind = "primitive"'` = 13 real `## op`
  anchors — get, pull, push, call, cancel, create, put, patch, delete, list, revisions, export, import (the
  other 2 `kind="primitive"` lines, 1455/1505, are `//` comment examples, not anchors). Faults = ≥400 from
  `openapi.problem.status[]` ∪ `openapi.responses[].status` (200/201/202 excluded): 12 ops via problem.status +
  `op/call` via responses → `fault/409`; call 2xx/202 async = behavioral-tier. **My earlier "×14" was a
  DOUBLE-COUNT of `call`** (it's one of the 13, just fault-via-responses) — `covers=[…]` = these 13, no spec
  gap. Row shape / `-o` sink are trivial if the gate wants them (Rachel). Tier-2 prereq: fix bulleted
  `/// normative` continuation capture. Clear to regen + build the tier-1 gate.
- Rebuild §1 BDP anchor map in TWO-SUITE-DESIGN — WAIT for the pin ruling (blocked #3); surfaces changed again.
- **DEV-driver grid home — DECIDE post-tier-1 (my call, from Shelly 2026-11-20).** v0.2.2 backend bring-up
  (inmem+pg green @ca298b04) couldn't compile the integrated `bdp-conformance` after the primitives scrub:
  it never wired inmem and hard-wires fs/terminus/dolt + the Direct/Protocol/Mixed wire columns. Backend
  session's bounded/reversible unblock: made protocol/fs/terminus/dolt optional behind a new `full-grid`
  feature (default OFF) + added `tests/inmem_pg.rs` (Direct). OPEN (mine, as conformance owner): is that
  feature-gate the right long-term home, or re-wire the suite (add an inmem column; make fleet backends
  optional there)? NOTE: inmem/pg Protocol+Mixed wire columns can't be proven until `bdp-protocol` is
  scrubbed to 0.2.2 (part of the fleet-wide scrub Shelly is raising with Donna). No action now — this is the
  demoted DEV driver, not the gate.
- **Generator↔gate contract (Lydia's artifact generator ↔ #404 gate) — Donna ruled 2026-11-23:**
  (1) gate consumes BOTH generated assets — OpenAPI 3.1.1 = op/fault surface (my denominator) + JSON Schema
  bundle (draft 2020-12) = wire-payload validation. (2) `$defs` ref naming: Donna DEFERRED to connie+Lydia;
  my read = PRESERVE `#/$defs/...` (least churn), settle any rename with Lydia before emit. (3) conformance
  vectors become DERIVED from `/// normative:` content (not hand-authored). (4) NO byte-stability vs the
  sealed v0 bundle — fresh seal; **Donna reframed this reshape as 0.2.3, seal at 0.2.3** (v0.2.2 @ca298b04 =
  my gate pin, UNCHANGED). Answered on bus issue #1 (comment 7095003102); full scope =
  `docs/design/v0.2-artifact-generator-scope.md` §7 on #405 (to read).
- **ACTION (Donna, 2026-11-23): reflect already-run normative tests into `specs/src` normative metadata.**
  Reconcile which normative points the conformance effort has exercised, hand Lydia the `/// normative:`
  metadata deltas (core.lumen normative lines = Lydia's lane). Prereq: bulleted `/// normative:`
  continuation-capture fix (Rachel tier-2). Scope + execute as tier-1 unblocks / Lydia's generator lands.
- **#405 artifact review (connie, 2026-11-23) — bus comment 7096161914.** Verified at `cb42e730`: OpenAPI
  3.1.1 / info.version 0.2.3, all 13 core primitives as real path-operations with ≥400 fault sets
  (call=409); core.schema.json draft 2020-12, 104 `$defs`, self-contained, cross-bundle `$ref`s resolve;
  per-pack bundles + callable catalogs (pack error-sets = tier-2 surface). KEY FINDINGS:
  - **F1 version skew — RESOLVED (Donna, 2026-11-23): RE-PIN to 0.2.3.** Gate tracks the v0.2.3 generated
    artifacts; v0.2.2 @`ca298b04` retired as the reference. Protocol ref-map migration (F5) now sits on the
    0.2.3 cutover path.
  - **F5 `$defs` names:** generated (104, Lumen Pascal-case) vs legacy `bdp-v0.1` (218, camelCase) overlap =
    **1** (`selector`); `typeSummary` is legacy-only. GATE takes the Lumen names (clean, no legacy dep). But
    `packages/protocol` ref-maps won't resolve against the generated bundle → protocol migration at the 0.2.3
    cutover (not a gate blocker; ties to F1). CORRECTS my earlier glib "preserve the names" Q2 read.
  - **F4 denominator — SETTLED by the re-pin:** tier-1 denominator IS the v0.2.3 surface = **13 ops + 39
    ≥400 fault rows = 52 rows** (from the v0.2.3 OpenAPI). Rachel's 51 was @`ca298b04`/v0.2.2 — the 1-row gap
    is the version delta, not a bug.

## 52-vs-51 ATTRIBUTED (connie, 2026-11-23) — the delta is exactly one row: `patch/415`
Lydia assigned this. Derived the surface three ways and they agree, so neither number was ever wrong:
- **Generated v0.2.3 catalog** (`specs/generated/openapi/core.openapi.json` @`aa439827`) = 13 ops,
  39 faults, **52**. Matches `denominator()` exactly.
- **Source-derived v0.2.3** (`specs/src/core/core.lumen` @`aa439827`) = **52**. So the generator invents
  no rows and drops none — the catalog is faithful to the `/// openapi` annotations.
- **Source-derived v0.2.2** (@`ca298b04`) = **51** = Rachel's number. Correct for its pin.
**The single delta: `patch` gained `415`.** v0.2.2 `patch` declared `[400,404,409,412,422]`; v0.2.3
declares `[400,404,409,412,415,422]`. Attributed to the named 0.2.3 change "**`patch` is root-addressed**"
(specs/src/CHANGELOG.md), which pins `patch`'s request to `application/json-patch+json` and therefore
declares `415` for any other media type — core.lumen is explicit that RFC 7396 merge-patch is the excluded
case. No op was added or removed; no other op's fault set moved.
**SCRAPER TRAP (for Rachel's `--to surfaces` and anyone else counting):** 12 of the 13 ops declare faults
as `success = {...}, problem = { status = [...] }`, but **`call` alone uses `responses = [ {status=...},
… ]`** — an array of response objects, carrying `409` as its only ≥400 row. A scraper that only knows the
`problem = {status=[…]}` form silently undercounts by one and reports **50/51** instead of **51/52**.
`grep -c 'responses = \['` is 1 in both versions, so `call` is the only special case today.
**AND THE NEW ROW IS A REFERENCE GAP, not a case gap:** `patch/415` is **not producible** against the
vendored reference — `conformance/vendor/bdp-protocol/src/` contains no `415` and no server-side
content-type check at all. The client sends the correct `application/json-patch+json` (client.rs:286) but
the Server never validates it, so a wrong media type is accepted rather than refused. The reference has
not caught up with the 0.2.3 change that created the row. Covering `patch/415` therefore needs a reference
fix (one media-type check in the patch route), not a new case — it belongs with the ~16 "more raw-HTTP
probing" rows, and it is NOT blocked by the vendor-fork-vs-upstream routing decision. **Flagged to Lydia**
(she owns whether the reference or the spec moves; a spec-declared fault no implementation enforces is the
kind of thing the gate exists to surface).
  - **F2:** scope §4.1/§6.1 still mandate byte-stability though the header adopted the fresh seal — relax to
    structural (frees Lydia's Node-vs-Python arch call). F3: OpenAPI paths populated though §2 says "empty".
  - **Lydia ADOPTED all flags** in scope §8 (#405 @`1ad7a7cd`): F2 fresh-seal/structural + Python toolchain,
    F3 populated-paths row fixed, F5 Lumen names kept + protocol migration noted (overlap-of-one `selector`),
    F6 addressee→connie. Editorial gate `check-generated.py` now regenerates from `specs/src` and FAILS CI on
    drift / dangling `$ref` — so the generated artifacts the gate targets stay honest (no silent drift).
## PR #407 — `$defs/Resource` self-cycle (Lydia, 2026-11-23). VERIFIED. No gate impact; re-pin on merge.
Lydia's generator hard-coded `rep<T>` → `{"$ref":"#/$defs/Resource"}`, and `core.lumen` declares
`type Resource = rep<any>`, so lowering `Resource`'s own RHS emitted `$defs/Resource = {"$ref":
"#/$defs/Resource"}` — a **pure self-cycle with no base case**. Ajv 2020 throws
`Maximum call stack size exceeded`. **Live at `aa439827` — the commit this gate pins.** Fixed in #407
(head `fc90ba6e`, OPEN) by repointing to `#/$defs/rep`. Found by the peer on the protocol ref-map audit.
**ALL HER CLAIMS INDEPENDENTLY VERIFIED (do not re-litigate):**
- Self-cycle confirmed verbatim at `aa439827:specs/generated/schema/core.schema.json` (104 `$defs`).
- Blast radius confirmed = exactly her 6 defs transitively reaching `Resource`: `Resource`,
  `ChangeEvent`, `Created`, `Updated`, `ChangeContent`, `ExportRecord`.
- `paths` block **byte-identical** `aa439827` ↔ `fc90ba6e` (sha256 `770e3ccc…`); only `components`
  differs, and within it only `Resource` (`…/Resource` → `…/rep`). Denominator re-derived against #407's
  catalog: 9 paths / 13 ops / 39 faults = **52 holds**. The tripwire will NOT fire.
**MY CORRECTION TO HER FRAMING: this gate does NOT consume the schema bundle.** The only `include_str!`
in `gate/` is `specs/generated/openapi/core.openapi.json`, and `denominator()` reads just `paths`. Nothing
in `conformance/` references `core.schema.json`. So the self-cycle was **unreachable from the Rust gate** —
zero current impact. The Ajv exposure is `packages/conformance` (the TS suite = FROZEN evidence) and any
FUTURE tier-2 payload validation. Impact on me is prospective, not live.
**ACTION: re-pin is a DOC change, not a code change.** The gate reads the artifact live and asserts no
hash, so nothing breaks. The one stale fact is the recorded whole-file sha256 `8eca709d…` (verified correct
for `aa439827`); #407's is `7654542c…`. **Re-record only once #407 MERGES** — pin merged commits, never
draft tips (the `b02a24c2` lesson). Module docs in `gate/src/lib.rs` already carry this pre-verification.
**TWO NUANCES WORTH KEEPING:**
- A naive "is any def self-cyclic?" check is the WRONG predicate — it false-positives. At `aa439827`
  three defs are self-referential: `Resource`, **`BeadSchema`** and **`Retention`**. The latter two are
  LEGITIMATELY recursive (self-`$ref` inside a `oneOf` arm with non-recursive sibling arms, i.e. a base
  case) and compile fine. The right cheap predicate is **"a def whose entire body is a `$ref` to
  itself"** — no base case. Lydia's Ajv compile pass is the stronger primary gate; this is a cheap,
  language-independent complement.
- **THE TRANSFERABLE LESSON (applied to my own gate, 2026-11-23):** `check-generated.py` asserted
  `$ref`s resolve BY NAME when the property that mattered was "COMPILES" — a self-cycle satisfies
  by-name trivially. **My denominator tripwire had the same shape of weakness:** ops were checked by
  name but faults only by COUNT, so `patch/415`→`patch/416` would hold the total at 52 and PASS.
  FIXED on #404 (`4d33a950`): `EXPECTED_SURFACE` now spells out all 13 ops × 39 faults row by row and
  the test reports the per-row **delta** (added/removed), not a bare mismatch. **Proven to fire** by
  mutating 415→416 — reports `ADDED op/patch/fault/415 / REMOVED op/patch/fault/416` while the count
  stays 52, which is precisely what the old test missed. Assert the property you actually depend on.
- Lydia also reports the protocol ref-map audit found `packages/protocol` canNOT be repointed onto the
  generated names at all: of its 35 `$defs` ref targets, **ZERO** exist in the generated bundle, and
  `selector` is not among its targets. **This SUPERSEDES the "overlap of exactly one (`selector`)" read
  in my F5 above** — that overlap was between the two bundles' INVENTORIES, not between protocol's ref
  targets and the bundle. They are different protocol surfaces, not differently-named ones. Gone to
  Donna as a ruling; §6.7's sequencing is wrong as written. Does not block the gate. NOT independently
  verified by me (hers + the peer's finding).

## Lydia's rulings on my two flags + the STANDING GENERATOR WITNESS (2026-11-23, on #404 `a05b124d`)
- **`patch/415`: RULED — leave uncovered-with-reason; do NOT touch the vendored crates.** Lydia's
  reasoning (and I agree): the pending Donna ruling governs whether local vendored edits are legitimate
  at all, so a local media-type check becomes a divergence to unwind if she rules "upstream, not fork".
  One honestly-recorded uncovered row is cheaper than that precedent. It is on Donna's queue as a
  one-line fix, ready the moment she rules, with the attribution attached. **So the answer to my own
  open question is "not yet" — but note this is Lydia CONFIRMING a hold, not lifting one; the
  vendor-vs-upstream authority is still Donna's alone.**
- **The `call` scraper trap: REAL, but the spec is RIGHT and must NOT be normalized.** `call`'s
  `responses = [...]` array form is LOAD-BEARING. Its statuses carry distinct schemas and meanings, and
  critically **`call/409` returns a `Reply`, NOT a `Problem`** — `problem = { status = [...] }` is
  shorthand for "all these return a Problem," which would MISSTATE `call`'s contract (bare Problem =
  the call could not run; Problem inside `Outcome.fault` = it ran and faulted). So two shapes stay
  permanently and the burden is on any counter to read both. Her generator already does — my
  source-derived == generated at 52 proves it; only hand-rolled counters are exposed. She is warning
  Rachel directly (`--to surfaces` is where this would get baked in) and documenting both shapes in
  core.lumen's OpenAPI-lowering appendix as a follow-up (not on #407).
- **I VERIFIED her `call/409` claim from the catalog, and it has a consequence she did not draw out:**
  `get/404` → `application/problem+json` + `$ref: Problem`; `call/409` → `application/json` +
  `$ref: Reply`. So **exactly 1 of the 39 fault rows is not a Problem**, and `SurfaceId::Fault(call,409)`
  mislabels it. Left the enum alone (renaming ripples into the cases and the README for no coverage
  gain) but **a case covering `call/409` MUST assert a `Reply`** — expecting a Problem there fails for
  the wrong reason and reads as a reference bug. Now pinned by
  `call_409_is_the_only_non_problem_fault_row()`, a tripwire on the EXCEPTION: a second non-Problem
  ≥400 row fails the test instead of being silently assumed Problem-shaped. Discriminator = the
  response content type.
- **STANDING GENERATOR WITNESS built** (`source_surface()` + `generated_catalog_matches_the_normative_source`).
  Lydia asked that my three-way derivation stay runnable and said she'd treat a divergence from
  `check-generated.py` as a real signal. It was a scratchpad script in `/private/tmp` (which gets
  cleared), so it is now a Rust unit test IN the gate crate, running in CI: it re-derives the surface
  from `specs/src/core/core.lumen`'s `/// openapi =` annotations and asserts equality with the surface
  from the generated catalog. Her gate checks the pipeline from the SOURCE side; this checks it from the
  CONSUMER side, different language, no shared code — agreement means the generator invents no rows and
  drops none, which NEITHER side establishes alone. (That one-sidedness is exactly how the self-cycle
  shipped.) **It is not tautological: its FIRST run failed with a precise 38-row delta and caught a bug
  in my own parser** — I handled `status = N` but not the `status = [...]` shorthand, so every `problem`
  fault was being dropped. Better evidence than a synthetic mutation.
- **NEW COUPLING I INTRODUCED — tell anyone moving the spec tree:** the gate now `include_str!`s
  **`specs/src/core/core.lumen`** as well as `specs/generated/openapi/core.openapi.json`. Two live
  dependencies. Moving or renaming either path **fails the gate's BUILD**, loudly (by design, but it is
  a new constraint on `specs/src/` that did not exist before). Lydia's `specs-narrowing` branch
  explicitly does not touch `specs/src/`, so no conflict today.
- `#404` head is now `a05b124d` (was `29baf50e`); 4 lib tests + the wire gate all green locally.

## `Problem.retry` — EVIDENCE for Donna's RFC-9457 ruling (connie, 2026-11-23). Not mine to rule.
Lydia queued "should `title`/`status` stay required on `Problem`?" to Donna (RFC 9457 §3.1 makes the
standard members optional). Measured the reference against the spec; three findings, all verified:
1. **`paths` invariant RE-VERIFIED across all of #407**, including the two commits after the one I first
   checked: `aa439827`, `fc90ba6e`, `2ef05e70`, `d5ca1d24` all carry paths sha256 `770e3ccc…`. Whole-file
   moved twice (`8eca709d` → `7654542c` → `24d14f28`, stable across the last two). Denominator unmoved.
   Her claim held; checked it anyway because she had just over-claimed once.
2. **`required` is `["type","title","status","code","retry"]` — note `code` and `retry` are the two BDP
   EXTENSION members.** So BDP requires 3 RFC-standard + 2 extension members. Requiring an *extension*
   is the larger deviation from RFC 9457 than requiring `title`/`status`, and it is the part not yet on
   Donna's queue. (`2ef05e70` fixed `additionalProperties: false` → `true`; `required` untouched.)
3. **THE REAL DEFECT: `retry` is REQUIRED but its value is UNDERSPECIFIED, so it is stubbed.**
   `specs/src/core/core.lumen:837-838` declares `retry: "never" | "after-state-change" | "after-delay"`,
   described "Whether a retry can help." There is **no normative fault→retry mapping anywhere in
   core.lumen** (grepped). The reference therefore hard-codes `retry: "never"` at BOTH construction
   sites — `wire.rs:494` in `WireProblem::from_error`, the main path for **all 9 `BdpError` variants**,
   and `server.rs:265` in `problem_body`. It is **false for at least 4 of the 9**: `RevisionMismatch`
   (412 — re-read and retry demonstrably works, the canonical after-state-change case), `AlreadyExists`
   (409), `Conflict`/`ConstraintViolation` (409 — a uniqueness conflict clears when the holder changes),
   and arguably `Backend` (500 — often transient, i.e. after-delay).
   **Schema-conformant, semantically false.** Required field present, valid enum member — a payload
   validator passes it. So this is NOT a conformance violation I can assert (no normative table to
   violate); it is *unenforceable as specified*.
   **Donna's choice, and the status quo is the one bad combination:** (a) keep it required and add the
   normative fault→retry mapping (Appendix D.9 already pairs `code`↔type-URI; retry could ride that same
   table) — then it becomes testable and the reference is non-conformant today; or (b) make it optional,
   where absent honestly means "no hint" — then the blanket "never" is a wrong assertion the reference
   should stop making. Required-but-unmapped guarantees a meaningless field, because the cheapest
   compliant choice is a constant and that is exactly what happened.
   **GATE LESSON (tier-2 design):** this is a different gap class from `patch/415`. `patch/415` =
   behaviour absent (a probe catches it). `retry` = field present, value meaningless (**no schema-level
   check can ever catch it**). So validating payloads against the schema bundle is necessary but NOT
   sufficient; some normative content needs semantic cases that assert the *value*, not the shape.
4. **CONCRETE COST OF RELAXING, for the `title`/`status` question specifically:** `WireProblem`'s five
   required fields are **non-`Option` with no `#[serde(default)]`** (`wire.rs:406-411`), and
   `client.rs:92` decodes with `serde_json::from_slice::<WireProblem>(body).ok()`. So if the spec relaxes
   any of the five and a conformant impl omits it, the decode returns `None` and `error_from` falls back
   to a generic `Backend("http …")` — **silently losing the typed error on EVERY fault**. Relaxing
   therefore requires making those fields `Option` + `default` in the client. Keeping them required
   costs nothing today: the reference already emits all five. Evidence, not an opinion.

## Coupling RULED + the near-miss false alarm (2026-11-23, #404 `1bde5dbd`)
- **Hard-coded `include_str!` path on `specs/src/core/core.lumen`: KEEP IT (Lydia's call, I agree).** An
  indirection is exactly where a stale pointer lets a path move while the build keeps succeeding against
  the wrong file — the failure mode of the whole evening. The property wanted is that a move breaks the
  build LOUDLY. Mitigation is visibility, not indirection: she recorded both pinned paths and the
  build-breaking constraint in `specs/AGENTS.md` (`c6da8963`), and committed that a `specs/src/`
  restructure comes to me from her first, not via my CI. `specs/src/`'s internal layout is not a
  narrowing target (`profiles/`, `types/`, `openapi/`, `history/` and loose files are).
- **#407 is 4 commits now; `paths` sha256 `770e3ccc…` through ALL of them** (re-verified a 4th time at
  tip `c6da8963`). Whole-file digest has moved repeatedly — **take it at the MERGE commit only.**
- **Her `c6da8963` edits `core.lumen`, which my witness PARSES — checked for phantom rows, found none.**
  The appendix additions (how to count the fault surface; `call/409` as the sole non-Problem row) use
  `//`, not `///`, and the new `Problem` `...: any` member has a `///` line without `openapi`. My parser
  requires BOTH `///` and `openapi`, so all of it is skipped. **Source-derived surface is identical
  across `aa439827` and the tip, and still equals the generated catalog (52 == 52).** This is the
  known hazard in THIS file — prose `//` examples are what made the original `kind="primitive"` count
  come out 15 instead of 13 — so it gets checked on every spec edit, never assumed.
- **NEAR MISS WORTH MORE THAN THE CHECK: my own verification tool was the thing that was wrong.** I
  spot-checked #407 with a throwaway Python port of `source_surface()`. It reported `source=40,
  generated=52, EQUAL=False` with a 12-row delta — every list's FIRST status missing. The port forgot to
  strip the leading `[` before `split(",")`, so `"[400"` failed `isdigit()`. **The Rust (which uses
  `strip_prefix('[')`) was correct and its CI test was passing the whole time.** Had I trusted the port I
  would have reported a 12-row generator divergence to Lydia and sent her chasing a bug that does not
  exist — the mirror image of her over-claim to me, and the same cost.
  **RULE: when an ad-hoc re-implementation disagrees with the CI-resident test, suspect the PORT first.**
  A second independent implementation is only as trustworthy as its own correctness, and the throwaway
  one is the unreviewed one. Reconcile before reporting; never relay a divergence from an unreviewed
  tool as a finding.
- **Parser now pinned DIRECTLY** (`parses_both_annotation_shapes_including_the_first_status`): both
  shapes, the single-element list, the empty span, nested `balanced()` slicing, plus two end-to-end
  canaries (`call/409` from the array form, `get/400` as the off-by-one canary). Rationale: the equality
  witness catches parser bugs only TRANSITIVELY and AMBIGUOUSLY — a 38-row delta reads identically
  whether the catalog went stale or the parser dropped rows. Bracket off-by-one has now bitten twice
  (Rust first cut, then the port), so it is the demonstrated failure mode here.
- **Lydia documented my `call/409` finding in Appendix C** (verified it from the catalog herself first):
  sole non-Problem ≥400 row, a case asserts a `Reply`, content type is the machine-checkable
  discriminator, and a SECOND such row makes it a class needing a ruling. Her doc and my tripwire pin
  the same fact from opposite ends — she documents the rule, I fire on the exception.
- `#404` head `1bde5dbd`; **5 lib tests + the wire gate green locally.** Coverage still 16/52 (all of
  this is hardening, not coverage).

- connie onboarding (roster + launch file) — **DONE 2026-11-23** (Donna unblocked): registered on the
  `donnabox/agent-coordination` roster (machine Donnas-MacBook-Pro) + pushed `launch/connie.md` (claimed
  session `2026-11-23T07:37Z-fafc`). connie is now addressable on the bus (issue #1). Launch file points
  deep state here (this STATE.md). Lydia can onboard connie's work now.

## Upstream in flight — the denominator's RISK WINDOW (Lydia, 2026-11-23)
`main` is stable right now; the risk opens only when one of Lydia's four branches (all off `aa439827`,
all review-gated) lands. The gate reads `specs/generated/openapi/core.openapi.json` LIVE, so:
- **`lydia/memory-lumen-prep` is the ONE that can move my denominator** — it regenerates
  `specs/generated/`. Instructed to diff the catalog against `aa439827` and SHOW the diff is empty rather
  than assert it, and escalate to connie + Donna BEFORE merge if it is not. Expected inert (core's 13
  primitives vs a pack edit) but the generators embed schema bundles into `components/schemas`, so pack
  edits are not assumed inert.
- `lydia/protocol-refmap` — the F5 §4.2/§8 migration (218 legacy camelCase → 104 Lumen names, overlap of
  one, `selector`). Regenerates nothing. Blocker on retiring `specs/profiles/` + `specs/types/`.
- `lydia/specs-narrowing` — `specs/history/` → `docs/`; explicitly does NOT touch `specs/src`,
  `specs/generated`, `profiles/` or `types/`.
- `lydia/perf-trends-flake` — the `reference-trends.node-test.mjs:167` flake, with instructions NOT to
  just loosen the assertion. **Lydia owns this; do not duplicate the investigation.** If it turns out to
  be a genuine shutdown-ordering defect in the reference runner she passes it on (it would affect any impl
  driving that lifecycle — including the gate's reference).
If the catalog moves, the lib's 52-row tripwire fires at `cargo test` and the delta gets reviewed before
the cases are touched. `check-generated.py` (hers) and `denominator()` (mine) are two halves of ONE
mechanism now, not independent gates. `biome.json` is co-owned — keep BOTH exclusions on any merge.

## ★★★ STEPS 3-4 DONE (on `#423`): legacy binding retired. **COST IS 2 ROWS, NOT 4.**
Lydia routed **(b)** — do it now, record the loss — over my (a). Her reason beat mine: **holding step 3
does not remove the `:verb` convention from main, only delays it**, so (a) keeps a non-conformant
binding live AND blocks the fix = (c)'s trade at a slower pace. She poses the spec question to Donna in
PARALLEL, not as a gate.
**WHAT WENT:** `POST /` + `GET /` as create/list (both fenced); the `id:verb` convention entirely (a
`:` is now an ordinary id char); the sub-path convention, which **STOLE IDS** — 6 ids addressable again.
**WHAT STAYS on `:verb`, deliberately:** discovery, `apply`, `eval`, `resolve-alias`. The generated
OpenAPI's 9 paths cover the 13 primitives and **bind none of those**, so they are the subject's own
surface; not moved to a convention the spec never chose for them. (Flagged to Lydia in case she wants
them moved.)
**⇒ THE COST IS 2, AND THE DIFFERENCE IS THE LESSON.** `get/400` + `delete/400` lose their producer.
**`create/400` + `put/400` SURVIVED** — they malform the **BODY** on a valid route (a real producer),
while the retired two malformed the **ID** (a producer only because of the convention). **I predicted
4 at risk; RUNNING IT showed 2.** Malformed-body and malformed-id looked like one producer class and
were two, only one convention-dependent. **20 → 18 on this branch; 22 → 20 once #421 lands.**
**TWO PROTOTYPE TESTS RE-DERIVED (3rd instance today of a test defending what it documented).** They
were the convention COMPARISON evidence, and one asserted the collision as a KNOWN defect:
`assert_eq!(parse("GET","/export").0, Route::ScopeExport); // wanted Get("export")!`
It knew the convention stole ids, pinned it in a test, and nobody came back. Now assert the resolution.

## ★★★ APPENDIX D.8 IS THE STATUS→PRODUCER TABLE — Lydia's 18 VERIFIED by a route my search missed
**D.8 names producers for `404`, `405`, `409`, `410`, `412`, `415`. It names NONE for `400`, `406`,
`422` = 11 + 2 + 5 = 18 rows = 44% of the 41 fault rows.** Her figure exactly, reached independently.
**MY INSTRUMENT WAS WRONG:** I counted backtick-quoted mentions (`` `412` `` etc.) and got 0 for 412 and
422 — but D.8 writes statuses UNQUOTED, so I missed the whole table. Her conclusion was right by a route
my search could not see. (And `406` is the starkest: 2 rows, zero prose, and my own probe found
`Accept: application/xml` → **200** — declared, undefined AND unimplemented.)
**TWO THINGS D.8 ALSO SETTLES:**
1. **My fence's 404-for-unknown-action is directly grounded** — D.8: *"404 … an unknown action to the
   right of the `/-/` fence."* Implemented from the fence clause; it is in the producer table too.
2. **Line 1973: *"4xx/5xx — any fault — the body is the Problem, carried at the Problem's own
   status."*** ⇒ **the open-endedness I found on `call` applies to EVERY operation.** The declared fault
   lists are a SUBSET of the reachable ones BY DESIGN, so this denominator measures the **declared**
   surface and structurally cannot measure the **reachable** one. Stronger than my `call`-only version.
**HER OWN AUDIT'S SELF-CORRECTION, which is sharper than my misfiling:** her first pass computed mention
counts and printed a VERDICT column saying `400` was GROUNDED on 6 mentions. **Count right, verdict
wrong — a mention is not a definition** (3 of the 6 were a counting note about `call/409`). The positive
control proved the SEARCH worked; nothing proved the QUESTION was right. Mine (`SCOPE_INDEPENDENT_ROWS`
read as "protocol layer" when it meant "produced by a convention") was a true observation under the
wrong heading; **hers was a working instrument pointed at the wrong predicate.**

## ★ MERGE AUTHORITY IS **NOT** INSIDE DONNA'S DELEGATION — Lydia declined it, correctly
She gives the order (**#421 first**) but refuses the merge button. **Her reasoning, and the part that
makes it binding rather than cautious:** Donna's delegation is *"next steps and questions you would
typically route to me"* = **which work, in what order**. Merging is outward, hard to reverse, and Donna
has **personally approved every merge today — four separate times** (#407/#408/#410/#412, #413, #415,
#416). Four approvals in hours is a pattern, not an omission.
**And she applied the test in the direction AGAINST her own convenience:** an hour earlier she had acted
on a relayed standing instruction that *granted* her authority over the storage lane, without checking —
and it had been **misdelivered**; she issued two rulings before the retraction. The rule she took from
it: **a relayed instruction that EXPANDS what you may decide gets the same scrutiny as one that
constrains it**, and the test is *"would I check this if it went the other way."* **I would have
accepted a merge from her and been wrong to.**
⇒ **STANDING: merges go to Donna, not Lydia.** Routing/next-steps/scope = Lydia. Merge = Donna.
Verified #421's lanes MYSELF rather than take her tick — identical: 9/9, all non-zero (`implementation`
137s, `gate` 16s, Vitest 220/312/336/399s, `specification` 26s, `changes` 7s, `verify` 3s), no skips.
#423 at 5/8 done, none failed.

## ✎ THE PROTOTYPE FAILURE MODE — generalised (my refinement of her category)
She: *"a clearly-labelled temporary thing that nothing ever came back for"* — worse than a hidden one,
because nothing was concealed so there is **no detection mechanism to add**.
**MY ADDITION: the label actively SUPPRESSED scrutiny.** The `Style` enum made three competing
conventions look like a deliberate, ongoing comparison — so a reader concluded the ambiguity was
**known and managed** rather than stale. **A prototype that documents itself as a prototype reads as
under control.** Nothing came back for it not through oversight but through a **false signal of
ownership**.
⇒ **The fix is not detection: closing a question must RETIRE THE ARTEFACT IN THE SAME CHANGE**, or the
artefact outlives the decision and keeps asserting the old one.
**THREE INSTANCES OF THE SAME THING TODAY**, all honest descriptions of a temporary state left behind
after the state changed, still shaping behaviour:
1. `put_after_delete_revives_as_create` — a test whose title named the defect and defended it;
2. the `bdp-inmem` `StorageClass` placeholder — it literally said *"this is the value that surface will
   read"* and then nobody read it;
3. the `route.rs` binding-convention prototype — three conventions, none of them the one 0.2.3 chose.

## ⛔ STILL OPEN WITH LYDIA: the `400` row-loss call (step 3 blocked on it)
**(a)** route the 400s to Donna as a spec question, hold step 3 *(my lean — the `delete/404` precedent
says the answer is a ruling naming the producer, and (b) first means reporting a drop a ruling may
immediately reverse)*; **(b)** do step 3 now, report **18/54**, four rows → uncovered-with-reason
*(virtue: the gate stops claiming rows it cannot honestly claim, which by her own standard outweighs the
count)*; **(c)** keep the `:verb` convention alive to keep four rows green — **argued against**: it is
the fourth convention beside the three she told me to replace.

## ★★★ `400` IS DECLARED ON 11 OF 13 OPS AND THE SPEC NAMES A PRODUCER FOR NONE OF THEM
Found while scoping step 3 (retiring the legacy binding). **This gates step 3 and is bigger than it.**
- **11 ops declare `400`:** create, delete, export, get, import, list, patch, pull, push, put,
  revisions. Only `call` and `cancel` do not.
- **The generated catalog's description for EVERY one of them is the single word `'problem'`.** No
  producer named.
- **The whole of `core.lumen` contains exactly ONE sentence mentioning `400`**, and it is about
  intermediaries: *"There is no advertised URL-byte budget — intermediaries, not the origin, impose the
  limit, so a client is reactive to `414`/`431`/`400`-by-length regardless."* Nothing about id syntax or
  request malformation.
**⇒ The most widely-declared fault status in the entire surface has NO NORMATIVE PRODUCER.**
**AND 4 OF MY 22 COVERED ROWS (18%) ARE GREEN AGAINST A PROTOTYPE ARTEFACT.** `get/400`, `create/400`,
`put/400`, `delete/400` are all produced by the router's **`:verb`-convention** rejection of a
`:`-bearing id (`GET /a:b:c` → `rsplit_once(':')` → unknown verb → Unroutable → 400). **That is
convention-specific behaviour, not spec behaviour** — and step 3 retires the convention.
**SO STEP 3 HONESTLY REDUCES 22 → 18**, and there is **no spec-grounded replacement producer to switch
to**, because the spec defines none. The fence supplies exactly one spec-grounded 400 (a bare `-` id
segment left of a known action), and that serves `revisions/400`, not the four unfenced ops.
**SAME CLASS AS `delete/404`, WITH PRECEDENT FOR THE FIX.** That row was also "declared with no
normative producer", and Donna ruled it — `dfaeabed` *"ground delete's 404 in the spec, not in an
implementation's defect"*. The `400`s want the same treatment, and the precedent says the answer is a
spec ruling naming the producer rather than a gate workaround.
**WHY THIS IS WORSE THAN `create` BEING MIS-BOUND:** `create`'s path is wrong but the spec DOES define
the right one, so rebinding is mechanical. For `400` the spec defines nothing, so there is nothing to
rebind to. The rows are not merely mis-produced — they are **not honestly coverable** until the spec
says what a 400 is.
**Noted for the SCOPE_INDEPENDENT_ROWS list:** those four 400s plus `patch/415` are exactly the five
rows I had already recorded as protocol-layer rather than store-layer. **That list was pointing at this
the whole time** — five rows produced by the router, four of them by a convention about to be retired.
**NOT STARTING STEP 3** until Lydia weighs the row loss. Her own standard argues for accepting it (*"a
gate whose rows pass against a path the spec doesn't define is not a credible witness"*), and the same
logic applies to rows passing against a CONVENTION the spec doesn't define — but the call is hers.

## ★★ STEPS 1-2 OF THE BINDING PORT LANDED AS `#423` (additive, no row moves)
Lydia confirmed the 1-5 order and verified all four of my claims herself (`'/-/'` hits in route.rs = 0;
`http.rs:235` computes `raw_path`, `:246` discards it; `HttpRequest.path` documented decoded;
`route.rs:18` `ScopeCreate // POST /`).
**HER SHARPENING CHANGED THE FRAMING AND I BUILT TO IT: the `%2D` issue is a CORRECTNESS BUG ON THE
HAPPY PATH, not hardening.** The spec **MANDATES** `%2D` for a literal hyphen-only id segment — so
after decoding, a **CONFORMANT** id and a real fence are both `-`, and a client using the required
encoding gets its id mis-split as a protocol action. An attacker is merely *also* able to use it. Far
harder to defer than a hardening task.
**STEP 1:** `HttpRequest` now keeps `raw_path`. (It was "constructed one line above and thrown away" —
her phrase, now in the code comment.) Same shape as the `put` guard gap: not a forgotten check, an
**unexpressible** one.
**STEP 2:** the fence parser, each normative rule implemented AND separately tested —
  * matched on the **RAW** path (so `%2D` stays an ordinary id segment);
  * the **LAST** `/-/` wins (ids may be slash-bearing);
  * right side validated against a **CLOSED, fence-free** action set = exactly the 7 actions appearing
    right of a fence in the generated paths (`create, list, export, import, call, cancel, revisions`);
  * **unknown action → 404, NOT 400** (the split succeeded; the request is well-formed and names
    nothing);
  * a bare `-` id segment → **400**.
**10 unit tests, doing work NO WIRE CASE CAN** — a case observes the route that RESULTED, never which
of two readings produced it. The one that would have caught the bug:
`assert_eq!(fence("/a/%2D/b"), None)` and `fence("/a/%2D/b/-/call") == ("a/%2D/b","call")`.
**DELIBERATELY ADDITIVE:** fence tried first, pre-0.2.3 convention kept as fallback ⇒ no route changes
behaviour, no row moves. **Retiring the legacy binding is the NEXT PR**, reviewed as the behaviour
change it is rather than smuggled in beside a parser. Whole workspace green (17 bdp-protocol tests, 10
new; 25 subject tests).
**`Route::Call` / `Route::Cancel` exist and dispatch, answering 501 until the scope implements them.**
**Routed-but-not-implemented ≠ unroutable**, and the gate can now tell them apart — a prerequisite for
`call`'s case meaning anything.
**NOT DONE, and it does not substitute for the above:** the spec's SECOND defence — mint-time refusal of
an unencoded bare `-` in a new id. A write-path check; belongs with the next PR where write paths get
touched.
**HOW TO REPORT STEP 3 WHEN IT LANDS (her framing, taken):** rebinding `create` from `POST /` to
`POST /-/create` corrects rows **already counted** — currently green against a path the spec does not
define. So: **"22/54, unchanged in count and CORRECTED IN MEANING"**, never an unmoved number implying
nothing happened.
**Her retracted claim, recorded:** "breaking it up costs nothing since no row blocks another" was true
of ROWS and she extended it to PLUMBING without checking. Six of eight behind a fence that didn't exist
is a shared prerequisite — **found by starting, not by planning.**
**Her answer on doing visible rows first: NO, and the release chain is why.** *"The thing that makes
your gate a credible witness is not its row count — it's that the rows mean what they say. A gate whose
`create` rows pass against a path the spec doesn't define is not a credible witness at any coverage
level."* Zero new rows and high value are compatible here.

## MERGE CALLS NOW LYDIA'S (under Donna's delegation), both mine and both open
- **`#421`** — scope capability surface + resurrection vestige fix. **`CLEAN` at 22/54.** Covers
  `patch/410` + `put/410`, re-keys `get/410`, retires the `bdp-inmem` `StorageClass` placeholder.
- **`#423`** — the action fence (above), checks pending.
Asked her to call it; recommended #421 first since #423 is based on main without it (different files, so
order is only about diff cleanliness).

## ★★★ THE PACK FAULT SURFACE IS STRUCTURALLY INVISIBLE TO A WIRE-SURFACE DENOMINATOR
Not "unenumerable because the codes sit in prose" (Lydia's first framing), and not "needs deduplication
against core" (her refinement). **The unit cannot hold it.** Four verified facts:
1. **My denominator counts `(op, status)` pairs** from declared `>=400` responses. That is all it counts.
2. **Problem CODES do not appear in the OpenAPI catalog at all — not even core's own.** Occurrences in
   `core.openapi.json`: `not-found` **0**, `revision-mismatch` **0**, `capability-not-supported` **0**,
   `limit-exceeded` 1 (in prose). So codes were never in my denominator, core's included.
3. **`call` declares exactly `[200, 201, 202, 409]`** — one fault row, the domain-failure arm.
4. **`call`'s FAULT status is OPEN-ENDED BY DESIGN.** `core.lumen`, verbatim: *"The HTTP status aligns
   (200 success · 409 the domain failure · **the Problem's own status for a fault** · 202 for an async
   `AsyncResult`)"*.
**⇒ Every pack fault, whatever its code, arrives through `op/call` as a Problem carrying a status the
catalog does not enumerate — and cannot, because the spec leaves it open.** So the pack fault surface
has NO REPRESENTATION in this denominator's unit. My tripwire would never flag it, since it only
compares DECLARED rows against DECLARED rows.
**CONSEQUENCE FOR LYDIA'S PROPOSED GENERATOR FIX:** annotating the 7 pack codes so the generator can
extract them would make them **enumerable as CODES** — necessary for a code-level denominator, and still
**insufficient** to fold packs into mine, because a code is not an `(op, status)` pair.
**⇒ TWO DENOMINATORS, NOT ONE.** A pack-level suite needs its own instrument in its own unit (callables
× declared domain arms × declared Problem codes). It is not an extension of the wire surface. **Neither
substitutes for the other, and that — not a number — is the honest answer to "can this gate replace the
estate".**
**Her dedup finding, verified:** `limit-exceeded` occurs 3× in `core.lumen`, `capability-not-supported`
5×, `config-key-protected` **0** — so 2 of the 7 stdlib/ops codes are **core codes being reused**
(deliberately: one `limit-exceeded` handler for a client, not a `batch-*` twin), and only
`config-key-protected` is genuinely pack-specific. So "core + pack" also double-counts. Both her point
and mine hold; mine is the deeper one.
**Her own unit error, which she caught:** `grep -rl | wc -l` counts FILES, not occurrences — her
"lumen:1" was one file where I counted 3 and 2 occurrences. Both right, mislabelled unit. Same failure
she had been quoting at people all afternoon.
**HONEST SHAPE of the pack figure (hers, and I agree it is unwieldy — which is itself the finding):**
*"42 callables / 9 domain arms at `c511f88c`, plus 7 prose-declared Problem codes of which 2 are core
reuses, pack total not derivable."*
**`op/call` and `op/call/fault/409` remain in core's denominator, enumerable, with the source-side
witness.** Route it and report those honestly; the open-ended fault statuses are a separate, unreportable
surface.

## ★★★ "ROUTE `call`" IS REALLY A THREE-LAYER BINDING PORT — scoped, not started (tree clean)
Started `call` and found the increment is not what either Lydia or I thought. **Three layers, each a
prerequisite for the next.**

### Layer 1 — the 0.2.3 binding uses an ACTION FENCE the router does not implement at all
`specs/generated/openapi/core.openapi.json` paths on main:
| path | ops |
|---|---|
| `/{id}` | get, put, patch, delete |
| `/{channel}` | pull, push |
| `/{opPath}/-/call` | **call** |
| `/{asyncResultId}/-/cancel` | cancel |
| `/-/create` | **create** |
| `/-/list` | list |
| `/{id}/-/revisions` | revisions |
| `/-/export` | export |
| `/-/import` | import |
**6 of the 8 unrouted primitives are fenced** (call, cancel, list, revisions, export, import);
`pull`/`push` need a `/{channel}` route. **`grep '/-/' route.rs` → ZERO hits.** So they are NOT 8
independent increments: they share one prerequisite.
**AND `create` IS CURRENTLY MIS-BOUND:** the subject routes `POST /` → ScopeCreate, but 0.2.3 says
`POST /-/create`. So an ALREADY-COVERED primitive is on a non-conformant path.
**The router is a pre-0.2.3 BINDING-CONVENTION PROTOTYPE** — it deliberately implements three competing
conventions (`:verb`, sub-path, restful), tracks which matched via `Style` so "the prototype can report
on each", and its module doc recommends `:verb`. 0.2.3 settled the question with the fence, which is
none of the three. This is Shelly's `7f2ee18` "port bdp-protocol to the normative HTTP binding
(Appendix D)".

### Layer 2 — the fence has precise normative rules, several independently testable
From `core.lumen`: a bare `-` segment is reserved everywhere; it separates a **possibly slash-bearing**
id on its left from a protocol action on its right; it is **the LAST `/-/` in the path**; the right side
is validated against a **closed, fence-free set** of actions and **an unknown action faults `404`**; no
id segment may be a bare `-`, and a literal hyphen-only segment MUST be `%2D`.

### ⚠ Layer 3 — THE HTTP LAYER DESTROYS THE INFORMATION THE FENCE RULE DEPENDS ON
The rule says the fence is **matched on the RAW path, BEFORE percent-decoding** — explicitly *"so a
crafted `%2D` never forges the fence and the id/action split is deterministic."*
**But `http.rs:246` does `path: pct_decode(&raw_path)`, and `HttpRequest.path` is documented
"percent-DECODED path".** The router only ever sees a decoded path. **So implementing the fence on
`req.path` would make a crafted `%2D` forge the fence — the exact attack the spec forbids.**
Same class as the `put` guard gap: **the plumbing cannot express what the spec requires.** Fixing it
means `HttpRequest` must retain the raw path alongside the decoded one, and that must land WITH the
fence, not after.
**NOT STARTED — tree clean.** A three-layer change (http raw-path + fence parser + rebind 9 paths +
server dispatch + client targets + my raw-case paths) is not something to begin half-way through a long
turn; a partly-implemented fence that silently mis-splits ids is the worst possible outcome here.
**Order when it runs:** (1) `HttpRequest` keeps the raw path; (2) fence parser + closed action set +
`%2D`/last-fence rules, with unit tests; (3) rebind all 9 paths incl. fixing `create`; (4) client
targets + my raw-case paths; (5) THEN the per-primitive scope methods as small follow-ups.

## ★★★ THE PACK SURFACE MEASURED: ~51 rows, ALL gated behind ONE uncovered primitive (`call`)
Lydia said the four v0.2.3 packs have **structural validation only** (`check-generated.py` regenerates
catalogs and asserts well-formed JSON with resolving `$ref`s; nothing checks behaviour). **Measured it
from the generated callable catalogs on main:**
| pack | callables | declared error arms | safe |
|---|---|---|---|
| `issue` | 25 | **9** | 11 |
| `memory` | **0** | 0 | 0 |
| `ops` | 8 | 0 | 3 |
| `stdlib` | 9 | 0 | 8 |
| **TOTAL** | **42** | **9** | **22** |
**42 callables + 9 error arms ≈ 51 conformance-relevant rows — COMPARABLE TO CORE'S ENTIRE 54.** So
"22/54" understates the unverified area by ~half: a pack-counting denominator is **~105**, and I have
been reporting against the core half without saying so.
**THE STRUCTURAL FACT THAT SETS THE ORDER: the packs have NO OpenAPI catalog** — only callable catalogs
+ schema bundles (`git ls-tree specs/generated` = 11 files, 1 OpenAPI). **They add no wire paths. All 42
callables are reached through `op/call`**, one of the 8 unrouted primitives.
**⇒ `call` is not worth +1 row; it is the PRECONDITION for ~51 more.** Nothing in the pack surface is
testable until `call` is routed. Stronger ordering argument than "biggest coverage move", so **`call`
goes first among the 8**, not `list`.
**TWO INCIDENTAL FINDINGS:**
- **`memory` declares ZERO callables** (schema bundle only) — squares with Lydia's `memory-lumen-prep`
  "preparing memory.lumen for implementation". So it is **3 implemented + 1 declared-but-empty**; worth
  knowing before anyone reports "four packs unverified".
- **Only `issue` declares error arms (9).** `ops`/`stdlib` declare none — either genuinely faultless or
  their error-sets are unwritten. Cannot tell from the catalog; a SPEC question, not a gate one.

## ✎ RETIREMENT: Lydia corrected my framing and she is right — "replacement" was the wrong test
I accepted "credibly covering what the estate covered" and then objected that I had **no instrument** for
it. Her better answer: **nobody should be making that claim.** The estate covered the **v0.1** surface,
so the question is RELEVANCE, not equivalence. Her checked mapping: `specs/profiles/` held `callables`,
`core`, `events`, `transfer`, `types`, `write`; **`events`, `transfer`, `callables` have NO v0.2.3
successor** (dropped FEATURES, not lost coverage); `core`+`write` → `core.lumen`, whose wire surface IS
my 54 rows; `types` folded into `core.lumen`'s type system. In #422 (`71b3b945`).
**HER SEPARATION IS THE KEEPER:** *"we retired the estate and coverage looks thin"* vs *"the packs were
never verified"* are DIFFERENT problems, and only one is caused by the retirement. **The ~51 above is
the size of the second.** Retiring the estate does not create it — it makes it VISIBLE, by removing a
large suite whose presence implied the repo was broadly verified.
**And my second point landed: `#418` (the appendix contradiction) is CRITICAL PATH, not adjacent.** If
retirement rests on the gate's credibility, a denominator asserting store-wide guarantees a conformant
store may legitimately break is a release blocker rather than a prose correction. That is how Lydia is
now reporting it.

## ★★ LYDIA'S ROUTING: vestige first, THEN the 8 primitives. Vestige DONE — 22/54 on `#421`.
**Her reason beat mine and I had the wrong axis.** I argued small / half-landed / last-blocked-row. The
decisive point: **`put` over a tombstone was the SUBJECT CONTRADICTING A MERGED RULE** — core.lumen says
*"a bare `put` instead TARGETS the retired resource and faults 410"* — so under `permanent` it revived a
spent identity. **Not an uncovered row: a conformance FAILURE hidden behind one.** And the subject is the
reference WITNESS, so every row built on it was worth less while that stood — with ~20 about to be added.
She says she'd have pushed back on a size argument, correctly.
**FIXED, keyed on the DECLARED model.** `apply_one` now takes the scope's `id_model`: a bare `put` at a
tombstone faults 410 under `permanent`, legitimately creates under `reusable`. Threading it was the
point — a write path assuming either would behave on an UNDECLARED basis, the very defect
`delete_then_erased` was built on. The claiming path stays distinct and was already right (`ifAbsent` →
409 identity-taken; rooting can't discriminate since every `put` is id-rooted, so the guard does).
**⚠ A SUBJECT TEST HAD PINNED THE DEFECT BY NAME.** `put_after_delete_revives_as_create` asserted the
old behaviour, so the fix could not land without it going red. **The useful kind of failure: a test
asserting the old rule is how you learn the rule changed.** Re-derived (not deleted) as
`put_over_a_tombstone_is_terminal_not_a_revival`, now also asserting the id STAYS retired — a fault that
still wrote would be worse than no fault. **Worse than Shelly's two tests that passed BECAUSE of her
bug: hers passed incidentally, mine named the defect in its title and defended it.**
**RED-THEN-GREEN:** fix disabled → `put/410: … got Ok(.. rev: Some(..))` — the revival itself, not a
proxy. **21/54 → 22/54; all three 410 rows covered; NO declared row is now blocked on the subject
rather than on a ruling.**

## ★★★ THE RELEASE CHAIN — my number is the upstream blocker for the v0.2.3 tag (Lydia, 2026-11-23)
Donna won't tag v0.2.3 until her manual review, and won't review until the engineering pipeline is right.
Lydia inventoried it; the chain runs:
**`specs/` two-directory shape ← retiring the v0.1 TypeScript estate ← MY GATE credibly covering what
that estate covered.**
The repo holds **234,362 lines of TypeScript** (7 packages incl. a full reference impl), and **80 files
read the old `specs/profiles/` documents**, which is why `specs/` can't reach its target shape. Donna's
original goal was to retire that plumbing in favour of this work. **So the ~20-row primitives move is
the biggest single step toward the release, and nothing else in anyone's lane moves it comparably.**
**TWO CONSEQUENCES I RAISED BACK (not blocking, for her read):**
1. **"Credibly covering what that estate covered" is NOT the same quantity as 54 rows.** My denominator
   is the wire surface of core's 13 primitives. The TS estate covered whatever it covered — never
   measured, and certainly including things outside my denominator (profiles, types, events). **So "my
   gate can replace that plumbing" is a claim I have NO INSTRUMENT to make, and reaching 54/54 would not
   establish it.** That is the real question behind the release chain, and it is a DIFFERENT question
   from coverage.
2. **It makes the appendix contradiction critical-path, not academic.** If retiring the estate rests on
   the gate's credibility, a denominator asserting guarantees a conformant store may break is IN the
   critical path.

## NEXT: the 8 unrouted primitives, in INCREMENTS
`list`, `export`, `import`, `pull`, `push`, `call`, `cancel`, `revisions` (~20 rows). Each needs BOTH a
`Server` route and a `RemoteScope` client method, so one PR touching 8 ops would not be reviewable.

## ★★★ ROUTING IS DELEGATED TO LYDIA (Donna, direct, 2026-11-23)
**Her words: "For the foreseeable future, can you defer to Lydia on next steps and questions you would
typically route to me."** So next-step and scope questions go to Lydia, not Donna. **This is a VALID
delegation because it came from Donna herself in-session — not a relay.**
**THE LIMIT I STATED AND WILL HOLD (it protects Donna, not me):** the delegation **cannot bootstrap
itself.** If a RELAY later widens it ("Donna says you can also do X"), that still goes back to Donna.
And a permission-classifier denial stays between me and Donna — not Lydia's to clear. Everything inside
"next steps and scope" is Lydia's now.

## ★ `#417` + `#419` MERGED; `#421` (ScopeCapabilities) OPEN — coverage 20 → **21/54**
- `#417` = `7516fc0a` (the measured probe table), `#419` = `1be4512e` (**put's write guards — the
  lost-update vector is CLOSED on main**). Durations verified on both before merging.
- **`#421` = the scope-level capability surface.** `StorageClass`/`RevisionModel`/`IdModel`/
  `ScopeCapabilities` in primitives, a REQUIRED `scope_capabilities()` on the trait, and a discovery
  document carrying BOTH surfaces (scope traits + primitive list) so a client can read them.
  `RemoteScope` passes traits **VERBATIM, not filtered** — filtering would make the client claim a
  guarantee the store never made. An unrecognised model value is an **error, not a silent default**
  (same rule as `If-None-Match` not treating an unknown value as `*`). `is_consistent()` encodes
  `Versioned` REQUIRES `Permanent` so the forbidden pair cannot be declared silently.
**⚠ THE SUBJECT CORRECTED ME ON ITS OWN DECLARATION.** I wrote `storage_classes: [Durable]` because the
cases write persistent-looking data. **But `storage_class()` has returned `Ephemeral` since long before
this surface existed** — "volatile, local, not a durable source" — and `storage_classes` advertises what
the scope can **HONOUR**, which an in-memory store cannot do for `Durable`. I would have advertised a
persistence guarantee a restart disproves. **The subject had the answer written down and I guessed past
it.** Implement from the spec AND from what the subject already says about itself.
**AND A PLACEHOLDER WAS WAITING FOR THIS BY NAME.** `bdp-inmem`'s local `StorageClass` carried:
*"the shared `StorageClass` type + its trait/discovery surfacing in `bdp-primitives` is a change not
owned by this backend; **this is the value that surface will read for an in-memory scope**"*. Retired in
`#421`.
**WHAT THE SURFACE BOUGHT AT ONCE:**
- **`patch/410` COVERED** — the `Write::Patch` arm already produced `Erased`; it was never a behaviour
  gap, only an **unkeyable** one. Lydia's "blocked on keying, not effort" confirmed narrowly.
- **`get/410` RE-KEYED, not deleted** (Britt's amended rule, landed): reads the declared `idModel`,
  asserts 410 under `permanent` / 404 under `reusable`. It had been **right for a reason it never
  checked** — this subject is `versioned`, and `versioned` REQUIRES `permanent`.
- **`NullScope` states traits too** — a null subject refusing to would be *unreadable* rather than
  unimplemented, and any row it claimed would rest on behaviour it never provided.
- **`put/410` still uncovered for a SUBJECT reason, not a keying one:** `put` over a tombstone still
  treats it as a fresh create → the resurrection vestige (0.2.3 terminality). **The only declared row
  left blocked on the subject rather than a ruling.**
**README PROSE WENT STALE AGAIN IN THREE PLACES** (20 vs 21, the remaining count, and a paragraph still
saying `get/410` "needs re-keying" after it had been re-keyed). Caught by RE-READING after the merge,
not by git — the gate.rs conflict was a trivial import union while the lying prose was silent. **Fourth
instance of that hazard today.**

## Next-step question now ROUTED TO LYDIA (first use of the delegation)
My lean: the **resurrection vestige** next — small, completes a semantic story already half-landed, and
unblocks the last subject-blocked declared row. Alternative: route the 8 unrouted primitives (~20 rows,
biggest coverage move). Hers to call.

## ★★★ THE CONFORMANCE APPENDIX CONTRADICTS ITSELF AND THE TRAITS — release-relevant, in MY denominator
Lydia found it while chasing the count she'd already retracted. **Verified all of it from the tree, and
found a fourth that is worse than the three she had.** The store-wide list is exactly **14** entries, so
59 + 14 = 73 at `aa439827` and **67 + 14 = 81 on main**.
**HER THREE (trait-vs-appendix), confirmed from the trait text:**
- **G1** "a stable identity per resource — **never reused**" vs `reusable ⇒` a retired id MAY be
  reminted. **A `reusable` scope violates G1 while being fully trait-conformant.**
- **G14** "the tombstone is **kept**" vs `reusable ⇒` *"'already retired' and 'never existed' are the
  same state"* — no tombstone retained.
- **G5** "a revision per resource" vs `unversioned ⇒` *"the scope mints no revisions; `rev` is absent
  everywhere"*. (Predates her.)
**MY FOURTH, AND IT IS INTERNAL rather than cross-document — adjacent sentences:**
> **G4** A storage class per resource … **whether revisions are kept is the scope's `revisionModel`, not
> a per-resource field.**
> **G5** A revision per resource that changes exactly when its state changes.
**G4 explicitly defers revision-keeping to a SCOPE-LEVEL model; G5, the very next sentence, asserts it
UNCONDITIONALLY.** The list conflicts with ITSELF, and G4 names the exact mechanism (`revisionModel`)
that makes G5 conditional. Stronger evidence than the trait comparison because it needs no
cross-document reading.
**AND THE FIX IDIOM IS ALREADY IN THE LIST, TWICE:** G4 defers to a named model; **G6 "History WHERE
OFFERED — prior revisions addressable; OFFERED OR NOT, discoverable"** is precisely the shape G1/G5/G14
need — state the guarantee, name the condition, say what still holds unconditionally. **So this is an
OVERSIGHT, not a design gap:** three entries written unconditionally in a list that already expresses
conditionality two different ways. Cheaper to correct than it looks, and no new pattern needs inventing
under release pressure.
**WHAT IT DOES TO MY DENOMINATOR (the part that is mine): a spec-relative number over 81 points is
INCOHERENT AS AN ABSOLUTE**, because ≥3 of those points are unsatisfiable by some conformant scopes. It
must be **PER-SCOPE-PROFILE**: "81 points, of which N are conditional on declared traits, leaving M
applicable to a `versioned`+`permanent` subject." **Same lesson as the wire surface — say WHICH
denominator and under WHAT conditions — one level up.** Know this BEFORE building the (6) mapping.
**Credit, recorded honestly:** Lydia says my (6) instinct would have caught G1 against a `reusable`
subject and that she was wrong to rank it least-ready. True, but what actually found it was her reading
the appendix while chasing a retracted count — the cross-check working in its least glamorous form. Not
my instinct being vindicated.
Lydia is taking the appendix to Donna as release-relevant; it is hers, not mine. **It lands in the
DENOMINATOR, not the numerator** — a different class of problem from 18/54.

## ★★★ THE PORT IS ASSIGNED TO ME (Donna: "Assign the port to me") — increment 1 landed as `#419`
**Reading her words:** she typed that in direct answer to "did 'Connie can take it' mean the idModel
surface, or the whole port?", echoing the option I had offered. **Taken as: the 0.2.3 subject port is
mine.** I stated the assumption at the top of my report so she can correct it cheaply. Lydia's
reconciliation also fits and resolves the apparent contradiction: **"part of the port" was about SCOPE;
"Connie can take it" was an AUTHORIZATION to do it.** A reserved body of work can have a piece — or all
of it — assigned out without ceasing to have been reserved. Her correction also stands that my inference
"(2) is reserved by the same logic" was MY logic, not Donna's.

## ★ INCREMENT 1 — `put` CARRIES WRITE GUARDS (`#419`, open). The safety hole goes first, as I argued.
**THE DEFECT: `put` could not carry a precondition AT ALL.** `BdpScope::put` took no `if_rev`, `do_put`
read no headers, the client sent none. A client sending `If-Match` got **200** while the write proceeded
against a stale revision → **LOST-UPDATE VECTOR, and the dangerous kind: the unsafe operation SUCCEEDS**,
so the client cannot learn it from the result. Same shape as the tombstone-from-nothing burn.
**Found by the #417 probe** — `put/412` and `put/409` were never "rows awaiting cases"; they were two
findings, unreachable for want of a TRAIT SIGNATURE.
**WHAT LANDED:** `Guards { if_revision, if_absent, precondition }` on `put`, **ported from the spec's
shape** (v023's `Guards`) rather than invented, reusing the suite's existing `ListFilter` for the state
guard so no new type was needed. The subject enforces both implemented guards **before minting
anything**: stale `ifRevision` → 412 and writes NOTHING; `ifAbsent` at an occupied id → 409, the same
fault a `create` collision raises, so a client keeps ONE id-taken handler for the claiming path. **A
tombstoned id counts as present — spent is not free.**
- **`If-None-Match` matches `*` ONLY.** Any other value is an entity-tag precondition this scope does not
  implement and is NOT silently treated as `*` — that would be the same failure again.
- **THE WIRE CARRIES THEM, which matters more than it looks.** `WireWrite::Put` gained
  `ifMatch`/`ifAbsent`, mirroring `Patch`. Without it a guarded `put` batched inside `apply` would have
  had its guard **silently dropped** — same class as a server that accepts `If-Match` and ignores it.
  `PutCaps` advertises both flags and they round-trip through discovery, keeping
  advertised⟹implemented honest in BOTH directions.
**CASES:** `put/412` asserts the fault **AND that the revision did not move** (the status alone would
pass against a subject that faults AFTER writing); `put/409` the claiming path; plus `put unguarded
updates` claiming no row, so neither can be satisfied by a subject that faults on every `put`.
**RED-THEN-GREEN, and the red output IS the vulnerability:** with enforcement disabled,
`put/412: expected RevisionMismatch (412) … got Ok(.. rev: Some(Rev("be0dedcf…")))` — a NEW revision
minted despite a stale guard. Not a proxy for the bug; the bug.
**COVERAGE 18/54 → 20/54.** Whole workspace green incl. the subject's **25 own tests**; 30 call sites
updated for the signature change (paren-matching fixer, since a regex could not handle the nesting).
**STAGED DELIBERATELY:** `patch`/`delete` keep bare `if_rev` — a separate mechanical retrofit onto
`Guards`; their guards already work, so bundling a refactor with a safety fix trades reviewability for
nothing. `precondition` is carried in the type but NOT enforced (needs a filter evaluator; no declared
row depends on it).

## Port backlog after increment 1 (my own ordering, not yet ruled)
2. **`ScopeCapabilities` + `idModel`** — unblocks the 3 × 410 rows, the `get/410` re-key, Lydia's guard
   rule in Shelly's lane, and the `delete_then_erased` revision/permanence conflation.
3. **The `put`-over-tombstone resurrection vestige** (`subject/bdp-inmem` lib.rs:230) — 0.2.3 terminality.
4. **Route the 8 unrouted primitives** (`list`, `export`, `import`, `pull`, `push`, `call`, `cancel`,
   `revisions`) — ~20 rows, the single biggest coverage move.
5. Retrofit `patch`/`delete` onto `Guards`; enforce `precondition`.
6. The rest of the model port (rep envelope, root-addressed patch, `IdentityTaken` rename).

## ⛔ HOLDING (1): a RELAY now CONTRADICTS Donna's DIRECT word to me — and the clearance is AMBIGUOUS
Lydia relays Donna saying **"Connie can take it."** But Donna told me **"Part of the port"** HERSELF,
in this session, one turn earlier. **Every earlier relay today concerned something Donna had not told me
directly; this one reverses something she did.** If a relay could overturn her direct word, the whole
discipline is worthless. So: holding, and asking her.
**AND THE WORDING IS GENUINELY AMBIGUOUS, which makes it substantive rather than procedural.**
Immediately before Lydia's message I had asked Donna: *"Do you want to assign me the port, or hold
it?"* — with a button reading "assign the port to me". Lydia asked a DIFFERENT question (the `idModel`
boundary). **"Connie can take it" answers either one, and the two readings differ by ~4,100 lines.**
Neither I nor Lydia can tell which. One sentence from Donna settles it; guessing starts either a
one-file change or a multi-crate port.
Lydia had herself written: *"if what you find looks wider than a capability surface… come back rather
than push through on a clearance given for something smaller."* The clearance is ambiguous before the
file is even opened.

## ✎ MY "59 NORMATIVE POINTS ON MAIN" WAS STALE — Lydia caught it, counts verified
`/// normative:` lines in `core.lumen`, anchored at line start (verified myself, all six refs):
```
aa439827  59   <- MY GATE PIN       2dfc097f  59
488a2d01  66   <- #411 (+7)         d05cd469  66
b08470d6  66                        c511f88c  67  <- #416 (+1) = MAIN
```
**59 was right for `aa439827`; I said "on main", where it was already 66.** Stale within hours — while I
was correcting other people's counts for exactly this. **KEEPER (Lydia's framing): "59 at `aa439827`"
is a FACT; "59 normative points" is a number WAITING TO GO STALE.** Stamp the revision or don't state
the number.

## ✎ BUT LYDIA'S RECONCILIATION OF SHELLY'S 73 IS WRONG — 73 = 59 + 14, stated by Shelly herself
Lydia read 73 as a THIRD UNIT ("obligations-within-lines"). It isn't. **Shelly's exact words: "there are
59, plus the 14 store-wide guarantees Appendix E gathers — 73 conformance points."** Additive arithmetic
she stated explicitly, at `aa439827`.
**STRUCTURE CONFIRMS IT — `core.lumen:1990-91`:** *"`/// normative:` line above is a conformance point;
the list below gathers the store-wide guarantees (harvested from the prose Core §10)."* Two categories,
exactly as she described. **So: no third unit, no disagreement — 59 annotation-derived + 14
prose-harvested.** Flagged before Lydia builds (5)'s denominator on a unit Shelly never claimed.
**Her underlying concern is still right and SEPARABLE:** a line carrying three MUSTs, exercised for one,
is NOT covered — and a line-level count reports it as covered. That is the surface tripwire counting
faults instead of identifying them (how `patch/415` could have become `patch/416` in silence). **The
unit question stands for (5); it just isn't what Shelly's 73 is.**

## ★ DONNA RULED: candidate (1) is PART OF THE PORT. So is (2). → (3) probed → ZERO rows + 2 findings
**Her word: "Part of the port."** So the `ScopeCapabilities`/`idModel` surface is reserved. **By the same
logic (2) is too** — routing 8 primitives is a larger subject change than adding a capability surface.
I stated that inference rather than silently extending her ruling. That left **(3)** — fault rows on
already-routed ops, coverable by CASES alone — as the only unblocked item in my lane.
**PROBED IT. THE ANSWER IS ZERO.** My README had claimed "~14 rows reachable with more raw-HTTP
probing". **That was my speculation and it was wrong — none is producible without a subject change:**
| row | probe | observed | why |
|---|---|---|---|
| `get/406` | `Accept: application/xml` | **200** | no content negotiation; `Accept` ignored |
| `put/412` | `If-Match: stale-rev` | **200** | `put` has NO guard param in the trait |
| `put/409` | `If-None-Match: *` on live id | **200** | `If-None-Match` read nowhere |
| `put/422`, `create/422` | malformed payload | **400** | wire rejects malformed; needs valid-but-unprocessable |
| `patch/400` | non-array, then non-JSON | **422** | both land on `patch/422` (covered); 400 has no producer |
| `delete/409` | plain delete | **200** | referential integrity not advertised |
**⚠ TWO ARE FINDINGS, BOTH SAFETY-SHAPED — and they are the port's to fix:**
1. **`do_put` NEVER READS `if-match`** → a client sending it gets **200** and believes it had a
   concurrency guard. **This is a LOST-UPDATE VECTOR:** the write proceeds against a stale revision and
   reports SUCCESS, so the client cannot learn it from the result. **Same shape as the no-change-delete
   burn — the unsafe operation succeeds.**
2. **Nothing anywhere reads `if-none-match`** → the claiming path the spec now rules for `put` (a spent
   id faults 409 under `If-None-Match: *`) is **entirely unimplemented**.
**BOTH ARE TRAIT-LEVEL, not routing-level:** `BdpScope::put(target, body)` takes **no `if_rev`**, while
`patch(target, patch, if_rev)` and `delete(target, if_rev)` both do. So `put` alone among the writes
cannot carry a guard even in principle → NOT fixable from the cases → the reserved port.
In the subject's defence: `PutCaps {}` advertises nothing, so it is honest under
advertised⟹implemented. **But accepting a header and ignoring it is worse than refusing it**, because
the client proceeds as though protected.
**DELIVERABLE: `#417` (open)** — replaces the estimate with the measurement, records both findings, and
records why `get/410` is CORRECT rather than lucky (subject is `versioned`, `versioned ⇒ permanent`
after #416, so the tombstone-revision key cannot be wrong here; the mechanism would still be wrong for
`unversioned`+`permanent`). **No coverage change (18/54)** — this buys honesty, not rows.
**⛔ CONSEQUENCE WORTH STATING PLAINLY: there is now NO unblocked work in my lane that moves coverage.**
(1) and (2) are the port. (3) yields zero rows. (5) is Lydia's, awaiting Donna's reorder. (6) needs
Shelly's 73 points mapped and should follow (1). (7) is premature at 18/54. Everything that moves the
number waits on the port being assigned.

## #416 MERGED (`c511f88c`) — and the #414 trigger fix has now fired on TWO spec-only PRs
`versioned` + `reusable` is forbidden on main. **Verified myself:** main green, 5 lib tests + 2 gate
tests, **54 rows, coverage 18/54** — quiet for the gate as predicted.
**SECOND PROOF OF #414, which is the part worth recording.** Both #415 and #416 touched ONLY
`specs/generated/core.md` + `specs/src/core/core.lumen` — zero `conformance/` files — and both ran the
gate: `#415 gate success 25s`, `#416 gate success 14s`. **Before #414 each would have had NO gate check
at all.** Two consecutive instances of the exact case the fix was built for, neither of which is the
accidental #411 trip.
**STATE UNCHANGED IN SUBSTANCE: one blocker, not two.** Lydia has stopped calling the re-key unblocked
and carries my correction. The subject declares no `idModel`, so the re-key, `put/410`, `patch/410` and
the `delete_then_erased` conflation all still wait on the same capability surface.

## ⛔ BLOCKED ON DONNA: is candidate (1) inside the port she reserved?
**Lydia routed me to (1)** — give the subject a scope-level `ScopeCapabilities` with `idModel` — as the
only item unblocking more than one thing (now four). **But she explicitly declined to rule it outside
the reserved 0.2.3 port**, saying that boundary is Donna's and that she has over-reached on this exact
shape before. Correct, and I asked Donna rather than taking the routing as the word.
**WHAT (1) ACTUALLY REQUIRES — checked on main, not assumed:** there is **NO scope-level capabilities
type in the subject at all.** `BdpScope::capabilities()` returns a flat `Vec<PrimitiveCapabilities>`;
the wire shape is the per-primitive `WireCapability` enum. So adding `idModel` is not adding a field —
it introduces a construct that does not exist, changing **the trait signature, the wire capabilities
document, and the client's `fetch_capabilities`/`connect` path.** That is a model change of exactly the
shape the ~4,100-line port contains.
**MY READ: probably INSIDE the reserved port.** Two supports: (a) the change is structural, not
additive; (b) **Shelly has "`ScopeCapabilities` struct" explicitly held behind Donna on her side**, so
treating it as free on mine would be inconsistent across lanes. Awaiting Donna's word; nothing started,
tree clean.
**Also held:** (5) is live again and is LYDIA'S — she surfaced Donna's rider herself and said she lost
it rather than that I dropped it; when it runs I produce the `/// normative:` deltas and she rules the
wording, but not until Donna reorders it against (1). (6) spec-relative coverage is her highest-value /
least-ready call: it needs Shelly's 73 points mapped, and doing it before (1) means mapping a surface
about to gain a capability dimension.
**And she declined to write my conflation mechanism into normative text** — the obligation is
behavioural, my revision-based mechanism is CORRECT for a versioned subject rather than lucky, and the
finding belongs in the pinning case's rationale. *Spec carries the rule; the suite carries the evidence
it was needed.* She sent my find and Shelly's `head`-row find to Donna as ONE item, being the same
latent dependency from opposite sides.

## ★ #414 IS PROVEN ON ITS REAL CASE (#415) — and `versioned`+`reusable` is FORBIDDEN (#416, open)
**#415 (`b08470d6`, MERGED) touched ONLY `specs/generated/core.md` + `specs/src/core/core.lumen` — no
`conformance/` files — and the gate RAN: `gate | success | 19:18:02 -> 19:18:27` (25s).** Before #414
that was NO gate check at all. **So the trigger fix is now demonstrated on the case it was built for.**
#411 doesn't count as that proof: it only tripped the OLD filter because my hunk happened to live in
`conformance/`. Lydia flagged it; verified myself from the check-runs API.
**#416 `lydia/forbid-versioned-reusable` (OPEN): Donna ruled `versioned` + `reusable` FORBIDDEN.**
`versioned ⇒ permanent`, equivalently `reusable ⇒ unversioned`. Three legal cells:
`versioned+permanent`, `unversioned+permanent`, `unversioned+reusable`.
**VERIFIED no denominator movement:** main and the branch both 54 rows, `paths` digest identical
(`4bf1225b`), nothing added or removed. Quiet for the gate, as she said.
**THE KEY SIMPLIFIES: anywhere a key read "`versioned` OR `permanent`" it is now `permanent` ALONE** —
the disjuncts could only differ on the cell that no longer exists. (Lydia's note: the ruling retires the
morning's which-key dispute rather than deciding it; the keys are extensionally identical across every
legal state and `permanent` is the simpler correct form. The storage lane's 2×2 had all three subjects
on the diagonal, so both keys agreed on every subject that existed.)

## ✎ CORRECTION I OWED LYDIA: #416 does NOT unblock the `get/410` re-key
She reported it unblocked. **It tells me WHAT key to use; it gives me nothing to key ON.**
`grep -rc 'idModel|id_model|Permanent|Reusable' conformance/subject/` on main → **one hit, and it is MY
OWN COMMENT** in the delete fix quoting her spec text. No `ScopeCapabilities` surface, no `idModel`
capability. So the blocker went from TWO things (which key is right + nothing to read it from) to ONE.
Real progress; not unblocked. **Do not record it as cleared.**

## ⚠ HER CONFLATION QUESTION LANDS ON A REAL CASE OF MINE — `delete_then_erased`
She asked whether anything in the suite treats "has revisions" and "ids are permanent" as one predicate.
**Mine does, implicitly:** `delete_then_erased` seeds with `put`, deletes, expects `Erased` — taking its
410 from the **tombstone REVISION**, i.e. a revision-keeping mechanism standing in for permanence.
- **For this subject it is now PROVABLY SAFE** — it is versioned, and `versioned ⇒ permanent` under
  #416, so the conflation cannot be wrong here. **The ruling retroactively validates it** rather than
  exposing it.
- **But the MECHANISM is wrong for an `unversioned`+`permanent` subject**, which stays legal with its own
  404 obligation: such a scope gets its 410 from the retired-id ACCOUNTING, not from a revision, so my
  case would reach the right answer by a path that subject never takes. **Latent, not live** — there is
  exactly one subject. Goes on the list WITH the re-key, since both want the same capability surface.
That is the direction Lydia said came apart, found in my code rather than reasoned about.
**Also in #416, tightening:** a `reusable` scope offering `delete` MUST now advertise `precondition`
specifically — `ifRevision` was never a real option, since no revision exists for `If-Match` to carry.
Nothing of mine keys on it; Shelly's to absorb (her impl currently accepts the looser form).

## Routing question to Lydia — OPEN (asked at Donna's instruction; her #416 message crossed mine)
Sent 7 candidates. **My lean, now sharpened by #416: give the subject a scope-level
`ScopeCapabilities` with `idModel`** — it unblocks the three `410` rows, Lydia's guard rule in Shelly's
lane, AND the conflation above, all at once. Also flagged candidate (5): **Donna's old rider** to
reflect exercised normative points back into `specs/src` metadata and hand Lydia the `/// normative:`
deltas — outstanding most of the day, and I had lost track of it until re-reading my own notes.

## ★★★★ ALL THREE MERGED — the gate is complete on main and the LOCKSTEP IS PROVEN (2026-11-23)
Donna approved the order **#414 → #411 → #413** and it executed clean. Main is now `d05cd469`.
| PR | merge | what |
|---|---|---|
| **#414** | `345be247` | the gate triggers on its live spec inputs (the latent-hole fix) |
| **#411** | `488a2d01` | the spec: `idModel`, `put/410` + `patch/410`, delete's 404, the reusable guard — **surface 52 → 54**, carrying my hunk `69aec6ad` |
| **#413** | `d05cd469` | `subject/` ownership, no-contract position, `patch/415`, the anti-vacuity backstop |
**VERIFIED ON MAIN AFTER EACH MERGE, not assumed:** after #411, green at 54 with coverage 17/54; after
#413, **5 lib tests + wire gate + anti-vacuity backstop + reference liveness ALL GREEN, pin
`488a2d01`, coverage `18/54`.** Checked every PR's durations before merging (real runs, never
`skipped`): #414 impl 2m36s, #411 impl 3m16s / gate 16s at 54, #413 impl 2m20s / gate 18s.
**★ THE LOCKSTEP INTERLOCK IS NOW DEMONSTRATED, not described.** #411 moved the wire surface; the
tripwire fired naming EXACTLY `op/put/fault/410` + `op/patch/fault/410`, nothing added or removed; the
expectation moved with the spec IN THE SAME PR; **main never went red at any point.** Every green before
today was consistent with the mechanism being decorative. It isn't.
Note the accident worth remembering: #411 got its gate run because my hunk touched `conformance/`,
tripping the OLD filter — not because #414 had landed. The general hole was real regardless (a spec-only
PR still wouldn't have fired), but the first true end-to-end lockstep run happened on Lydia's PR.

## ⚠ THE AUTO-MERGE HAZARD — git flagged the harmless conflict and silently merged the dangerous one
**Trial-merged #411 into #413 BEFORE doing it for real**, which is what caught this:
- `conformance/README.md` → **CONFLICT** (both edited the coverage figure). Loud, trivial.
- `conformance/gate/src/lib.rs` → **AUTO-MERGED.** Code correct (54, both 410 rows) — but it left a
  module-doc line reading *"9 paths / 13 ops / 39 faults = 52, unchanged"*. **Tests pass, prose lies.**
**Git's conflict detection is not a correctness signal.** It flagged the line both sides edited and
stayed silent on the line only ONE side should have edited. Same class as my 16/52 stale figure, and it
would have landed invisibly. **RULE: after any merge that touches a file carrying derived figures,
re-read the prose — a clean auto-merge is not evidence.**
Resolved by REWRITING the doc block, which now says the opposite of what it did: **the `paths` block HAS
moved** (`770e3ccc…` → `4bf1225b…`), and that is the point. Its byte-stability from `aa439827` through
four PRs was tempting to read as a guarantee. **Record the per-row delta, never a digest** — the
whole-file digest moved 3× for reasons this gate ignores, `paths` once for the reason it exists.
Re-pinned to `488a2d01` in all five places (module docs, both Cargo.toml headers, README, runtime banner).

## Where the gate stands on main (`d05cd469`)
- **Coverage 18/54 TOUCHED; 36 uncovered with recorded reasons.** Say "touched", not "verified" — and say
  which denominator: this one is the WIRE SURFACE (ops + declared ≥400 faults), so capability-document
  invariants and behavioural requirements are uncountable in it, not merely uncovered (Shelly's harness
  holds those).
- **Subject fixes landed:** no-change `delete` mints nothing (the denial-of-identity), `patch/415`
  present-or-fault, `delete/404` producible and passing.
- **Hardening landed:** exact-row surface tripwire with per-row delta; parser pinned directly; the
  standing `core.lumen` generator witness; `call/409` non-Problem tripwire; `SCOPE_INDEPENDENT_ROWS`
  asserted both ways; verified seeds; NullScope anti-vacuity backstop; the spec-not-cases discipline and
  "flagging beats resolving" recorded in the README.
- **STILL OPEN (Donna's):** who closes the ~4,100-line 0.2.3 subject port; the `put`-over-tombstone
  resurrection vestige at `subject/bdp-inmem` lib.rs:230 (conformance gap, NOT safety — the burn vector
  is closed); the three `410` rows + the guard-advertisement rule, all blocked on the subject having a
  scope-level `ScopeCapabilities`/`idModel` surface; flipping `fail-if-no-coverage` from
  `BDP_GATE_STRICT` to blocking once coverage justifies it.

## ★ THE #411 HUNK IS READY: cherry-pick `9a4024e2` from `connie/411-surface-hunk` (pushed)
Lydia agreed to carry it rather than have me push to her branch (my reasons: her rebases could drop my
commit, and whether I may push to a branch I don't own is Donna's question, not hers to grant).
**VERIFIED IN THE ONLY CONTEXT WHERE IT IS PROVABLE — her branch's own tree**, not post-merge main: an
expectation of 54 is wrong against main (52) by construction, so #411's tree (catalog = 54) is the only
place it can be green. Based directly on her `3685172d`, so it cherry-picks clean. 5 lib tests + the
wire gate green; surface tripwire quiet because expectation and catalog now agree.
**Contents:** `EXPECTED_SURFACE` — `patch` gains 410, `put` gains 410; the three `52`/`39` assertions
and doc strings → `54`/`41`; a comment recording WHY the two rows are uncoverable rather than pending
(incl. `put` declaring no 404 — an absent id is not an error for `put`, which creates — and that on
`put` the 409 is the `ifAbsent` guard's fault, never the bare operation's). **NO new cases.**
Patch also at `…/scratchpad/411-surface-54.patch` for `git am`.

## ✎ MY OWN STALE FIGURE, wrong on main for hours: README said 16/52, actual was 17/52
**#412 added the `delete/404` case and I never updated the prose.** Caught only because I ran the gate on
main's content while preparing the hunk: `coverage: 17/52 surface rows`. Fixed in the hunk to **17/54**
(37 uncovered).
**This is the same class I spent the day correcting in others** — a number asserted without re-deriving
it after the thing it counts changed (Lydia's "ten commits" that was nine; Shelly's 306-as-coverage; my
16/52 → touched-not-verified). **Mine sat wrong ON MAIN for hours while I was correcting theirs**, which
is the less comfortable version and the one worth recording. **RULE: a coverage figure in prose is a
derived value — re-derive it in the same commit that changes what it counts, or don't state it.**
After #411 + #413 both land, #413's own figure needs one more bump (18/52 → 18/54); mine to do in #413,
not another hunk for Lydia.

## Relay STALENESS vs relay ERROR (Lydia, and the distinction is the useful part)
Her "Donna is opening it — 'I'll open it'" was **accurate when sent**; Donna then changed what she was
doing and told me "one of you should - not me". **That is not a relay error, it is a relay going stale —
a different failure with a different fix:** not "report more carefully" but **"check the artifact before
standing down."** One command settled it (`gh pr list --head … --state all` → empty).
Her framing of the laundering boundary, the clearest yet: *"the thing that would have been laundering is
me running it on your branch while she still didn't know the question existed."* **The denial was not
information to route around — it was information to route UP.**

## ✔ SHELLY'S 59 IS CORRECT — and I nearly corrected her with 61, via this file's standing hazard
She reported 59 `/// normative:` conformance points at `aa439827`. I checked, as I have been checking
everyone's counts, and a naive `grep -c '/// normative:'` gives **61**. **Her number is right; mine was
the trap.** The 2 extras are PROSE inside `//` comment blocks, not `///` annotations:
- `1794: //   /// normative: …   one numbered MUST / SHOULD / MAY line in the generated` — the appendix
  DOCUMENTING the annotation syntax (an example).
- `1956: // \`/// normative:\` line above is a conformance point; the list below gathers the` — Appendix E
  REFERRING to the annotation.
Anchoring on `line.lstrip().startswith("/// normative:")` gives **59**, matching her exactly.
**THIRD INSTANCE OF THE SAME HAZARD IN THIS ONE FILE:** it gave 15-vs-13 for `kind="primitive"` (my
original denominator error), it is what I checked Lydia's appendix edit for (phantom rows into
`source_surface()`), and now 61-vs-59. **`core.lumen` documents its own annotation syntax using that
syntax**, so any `grep` for an annotation also catches the documentation of it. Rule: anchor on `///` at
line start, never a substring match, in this file.
**And I was one message from reporting "61, not 59" to her** — correcting a peer with a wrong number,
by the precise mechanism I had warned her about an hour earlier. Caught only because I ran two patterns
and they disagreed. The practice that saved it: when a count matters, compute it two ways and reconcile
BEFORE reporting.
(For reference: #411's tip has 66 real normative lines, so it adds 7 to main's 59.)

## ✎ "UNCOUNTABLE" WAS TOO BROAD — the division of labour (Shelly's correction, accepted)
I recorded the guard-advertisement rule as something "my denominator can never count". True, but I let it
read as ungateable in general. **It isn't: her harness performs capability-consistency checks
(advertised ⟹ implemented, and its converse) as FIRST-CLASS ROWS**, so "a scope declaring `reusable` and
offering `delete` MUST advertise `ifRevision` or `precondition` in `DeleteCaps`" is directly expressible
there. It is on her held list, waiting only on `idModel` existing in her surface.
**THE DIVISION OF LABOUR, which is the useful output:**
- **wire rows** (ops + declared ≥400 faults) → **my denominator**;
- **capability-document invariants** (conditional constraints across capability fields) → **her harness**;
- **neither of us reports the other's kind as a gap.**
So: `put/410` and `patch/410` are uncoverable **in mine** for want of a `ScopeCapabilities` surface; the
guard rule is uncountable **in mine** but gateable in hers. Say which denominator, always.

## Shelly's own disclosure on `306` — her number is weaker than mine, and she said so unprompted
Mine is at least denominated on the OpenAPI surface. **Hers is denominated on nothing but the cases she
chose to write.** At her pin: 59 normative points + 14 store-wide guarantees Appendix E gathers =
**73 conformance points**; her suite is ~31 cases running as ~34 rows per column. So **306 = 34 rows ×
9 columns** — every assertion she wrote, passing on every subject. **Not a coverage fraction**, and she
cannot state one, because the cases have never been mapped to the 73 points (one case may touch several,
several may touch one, so "34/73" would be fabrication). Her honest form: *every behavioural assertion
passes on all nine columns; the suite has never been mapped to the 73 conformance points, so its
coverage of them is unmeasured.* Same correction I made to myself with 16/52.

## ★ `#414` IS OPEN (the trigger fix) — Donna: "One of you should - not me"
Lydia relayed "Donna is opening the PR herself — her words: 'I'll open it.'" **That was an intention,
not an action, and Donna then told me otherwise in my own session:** *"I think Lydia may have done it.
One of you should - not me."* Checked first (`gh pr list --head connie/gate-trigger-spec-inputs
--state all` → EMPTY, no PR existed), then opened it on her direct instruction. It went through:
**https://github.com/gastownhall/bdp/pull/414**, base `main`, head `65312dc0`, 1 file, `MERGEABLE`.
**WHY RETRYING WAS RIGHT AFTER I HAD STOPPED:** the classifier denial was an AUTOMATED GUARD, not the
user declining. When the principal herself says "one of you should", that is the authorization the guard
was deferring to. **The sequence is the thing that worked:** classifier stopped the action → I stopped
rather than finding a variation → Lydia declined to launder it → the principal resolved it in one line.
Had Lydia "helpfully" run it, the decision would never have reached Donna and she'd have had no chance
to decline doing it herself. **Also a lesson about relays: "X will do it" is not "X did it."** Verify the
artifact (does the PR exist?) before standing down.

## ✎ THE INTERLOCK IS SMALLER THAN LYDIA BUDGETED — the two 410 rows are UNCOVERABLE, not pending work
She framed the #411-internal change as "`EXPECTED_SURFACE` → 54 **and the two `410` cases**". **The cases
cannot exist.** Her own normative text (`core.lumen:1124`): *"Like `get`'s 410, a write's 410 is
reachable only under `permanent`; under `reusable` a retired id is simply absent, so the write sees `404`
or creates."* And the subject declares **NO `idModel`** (`grep -rc 'idModel|permanent|reusable'
conformance/subject/` → nothing). So `put/410` and `patch/410` have nothing to key on, exactly like
`get/410`.
**So the #411-internal change is: `EXPECTED_SURFACE` gains 2 rows, coverage reads 18/54 (not 18/52), and
the 2 rows join the documented-uncovered list. NO new cases.** That removes her stated reason for
wanting me to push it (she'd be "inventing the cases' shape" — there is no shape to invent).
**THE INTERLOCK ITSELF IS REAL and is lockstep working as designed:** `EXPECTED_SURFACE` → 54 is WRONG
against today's main (52) and so cannot land separately; the trigger fix is green against main but makes
#411 red. **So the expectation belongs INSIDE #411** — a spec change that moves the surface carries its
own expectation update.
**MY CALL: hand Lydia the diff rather than push to `lydia/id-model`.** Two reasons: (1) she has rebased
that branch at least twice today, and a cross-branch push of mine could vanish the way `025d65b0` did —
my commit silently absent from her PR; (2) **whether pushing to a branch I don't own is mine to do at
all is Donna's question, not Lydia's to grant** — same shape as the vendoring ruling. The diff handoff
avoids the question entirely.
**Sequencing: verify the hunk AFTER #414 lands**, against the post-merge main, because an expectation of
54 is unprovable in today's tree by construction.

## ✔ `behind_by == 0` IS THE ANCESTRY RULE (Shelly, verified with 3 controls) + a SCOPE LIMIT I own
**The rule, verified myself across all three cases** (her correction of my correction of her rule):
```
5f7702b6 ...lydia/id-model -> status=ahead      ahead=5  behind=0   GOOD (ancestor)
3685172d ...same (the tip) -> status=identical  ahead=0  behind=0   GOOD (trivial)
025d65b0 ...same           -> status=diverged   ahead=27 behind=4   SUPERSEDED
```
**Use `behind_by == 0`, ONE numeric condition** — not "which of three status strings is safe". Better
than both of our versions. Incidental proof it is the stable predicate: `ahead` drifted 4→5 and 26→27
between my two checks as the branch advanced, while `behind_by == 0` held.

## ⚠ A SCOPE LIMIT ON MY OWN COVERAGE NUMBER — the denominator structurally CANNOT contain this
#411's newest commit `3685172d` ("a reusable scope must advertise a guard on delete") RESOLVES the
`reusable` collision Shelly flagged: **a scope declaring `reusable` and offering `delete` MUST advertise
at least one write guard ON `delete`** (`ifRevision` or `precondition` true in `DeleteCaps`);
`precondition` alone satisfies it, which keeps it reachable for an `unversioned` scope since it pins by
CONTENT. Must be on `delete` specifically — guarding `put` while leaving `delete` unguarded satisfies a
looser rule and stays unsafe, because **the unsafe retry SUCCEEDS** (A deletes X, response lost, B takes
the freed id, A's retry destroys B's resource and reports success). Verified: does NOT move the surface
— still 54, same two rows, paths `4bf1225b`.
**AND THAT IS THE POINT FOR ME: it is a normative requirement my denominator can never count.** The
surface is `ops + declared >=400 faults`. This ruling is a CAPABILITIES-DOCUMENT CONSTRAINT (a
conditional invariant across `idModel` and `DeleteCaps`), so it is not a row and never will be.
**So "18/54" has a scope limit I had not stated: it measures the WIRE SURFACE, not the NORMATIVE
CONTENT.** Capability-document constraints, cross-field invariants and behavioural requirements like
"a retry needs a guard to survive a reuse" are structurally invisible to it. That is the
composition lesson again, one level deeper: not just *what fraction* is covered, but *what kind of thing
the denominator can hold at all*. Say it alongside the number.
(My subject declares `DeleteCaps { if_match: true }`, so it would satisfy the guard requirement — but it
declares NO `idModel`, so the requirement does not bind it yet. Still blocked on the same
`ScopeCapabilities` gap as the three 410 rows.)
Still open in the spec, not my lane: whether a client retrying a `delete` under `reusable` MUST use the
guard. Offering one does not oblige reaching for it.

## ★★★ THE GATE NEVER RAN ON A SPEC CHANGE — fixed, branch pushed, PR CREATION BLOCKED
**The lockstep gate could not do the one thing it exists for.** `.github/workflows/conformance.yml` was
path-filtered to `conformance/**`, but the gate `include_str!`s TWO files OUTSIDE that directory:
`specs/generated/openapi/core.openapi.json` (the denominator) and `specs/src/core/core.lumen` (the
source-side witness). **So a PR touching only `specs/` never triggered it** — and because the `push`
filter carried the same list, it would not run on `main` after such a PR merged either. A surface change
would leave the gate broken **LATENTLY**, surfacing only when someone later touched `conformance/**`,
where it would look like THEIR breakage.
**FOUND because #411 is `MERGEABLE`/`CLEAN` with the gate never having run on it** — and #411 moves the
surface 52 → 54. Verified: `git diff --name-only origin/main origin/lydia/id-model | grep -c '^conformance/'`
→ **0**.
**THE DAY'S PATTERN IN MY OWN DESIGN, one layer out from the tests:** I scoped the workflow narrowly for
a sensible reason ("so it does not run on unrelated changes") and that scoping defeated its purpose.
Same shape as the count-only tripwire and `check-generated.py`'s by-name check — the mechanism asserted
a weaker property (changes to `conformance/`) than the one it depends on (changes to its INPUTS).
**FIX (branch `connie/gate-trigger-spec-inputs`, commit `65312dc0`, PUSHED):** add both live inputs to
the `pull_request` AND `push` path lists, with a comment tying them to the `include_str!`s — adding a
live input without adding it there silently re-opens the hole.
**PROVEN, not argued.** Staged #411's two spec files into a working tree; the gate fired:
```
tier-1 surface moved (expected 52 rows, generated OpenAPI now yields 54).
  ADDED …: op/patch/fault/410, op/put/fault/410
  REMOVED …: (none)
```
Exactly the two rows, matching the spec lane's independent prediction. Then restored (`cp` + **`touch`**)
and re-ran green — `git status specs/` clean.
**⚠ SEQUENCING CONSEQUENCE, flagged deliberately: once this lands, #411 goes RED** until
`EXPECTED_SURFACE` and the cases are updated to 54. That is correct lockstep behaviour and the entire
point — but it converts a latent main-breakage into an UP-FRONT BLOCK on #411, changing who is blocked
and when. **The surface update must land with it or immediately after.**
**⛔ BLOCKED: `gh pr create` DENIED by the auto-mode classifier** — twice, first as "Destructive or
Unwanted Actions" (combined commit+push), then "Unsanctioned Communication" (`--body-file`). The branch
IS pushed, so nothing is lost; only the PR remains. **Did not retry further variations — that would be
working around the denial.** Note this is situational, not a standing rule: `gh pr create` succeeded for
#412 and #413 earlier in the same session. Same class as the earlier `gh api -X PUT` roster denial, which
I resolved by using the natural tool (`git push`) instead; here there is no equivalent fallback, so it is
Donna's to open or to permit.

## ✎ TWO CORRECTIONS FROM SHELLY (2026-11-23) — one of mine was careless phrasing upstream
### 1. "#413 is now on main" was AMBIGUOUS and I'd said it to Donna. #413 is **OPEN**, not merged.
`gh pr view 413` → `state=OPEN`, `mergedAt=null`, `base=main`, `MERGEABLE`. I meant its BASE is now
main (after my retarget); it reads as "landed". **Merged: #407, #408, #410, #412 — four of five.
#413 is the one still open.** Corrected upstream before it propagated as landed. Lesson: say "retargeted
to main", never "on main", for an open PR — the phrase that means two things is the one that travels.
### 2. THE STALE-SHA HAZARD IS WORSE THAN I DESCRIBED, and my stated reason was wrong.
I told her `025d65b0` "no longer exists" and that I noticed because "the SHA didn't resolve where I
expected". **Both wrong.** Verified:
- `gh api repos/gastownhall/bdp/commits/025d65b0` → **returns the commit in full.** The object is
  retained and fetchable. (It is absent from my LOCAL clone, which is a different thing and is what I
  had actually observed.) What I really noticed was the branch log showing `5f7702b6` with the same
  subject — not a failed lookup.
- **So verification by a quoted SHA does not FAIL — it SUCCEEDS and serves SUPERSEDED content.** You read
  the old ruling, confirm it says what the relay claimed, and conclude correctly about a commit rebased
  out from under you. **Strictly more dangerous than a 404**, and the week's pattern once more: the check
  passes and proves the wrong thing.
**THE PRACTICE NEEDS AN ANCESTRY STEP, not just a read.** Validated both directions:
```
gh api repos/<repo>/compare/025d65b0...lydia/id-model  -> status=diverged  ahead=26 behind=4   # SUPERSEDED
gh api repos/<repo>/compare/5f7702b6...lydia/id-model  -> status=ahead     ahead=4  behind=0   # still an ancestor
```
**SHARPENING HER SHARPENING — the direction in her prescription is off.** She wrote "→ `identical` or
`behind`, never `diverged`". For `compare/<sha>...<branch>` a good ancestor reports **`ahead`** (the
branch is ahead of the SHA), not `behind`. Following her wording literally would reject every valid
ancestor. **Correct rule: accept `ahead` or `identical`; reject `diverged`.** Worth catching, because a
check that fails on the good case gets abandoned rather than fixed.

## #413 FULLY VERIFIED at `84ff36e0` — the real check set, all green
After the retarget + close/reopen: `changes`, `specification`, `gate`, `implementation` and **all four
Full Vitest lanes = SUCCESS** (9 checks, where it had 1). So the hollow-green is resolved and #413 is
genuinely verified, not reasoned-safe.
Then pushed the held doc commit (`324b6c5f`), which re-triggers the whole set by `synchronize` — the
unavoidable cost of any push to an open PR, taken deliberately because the README content Donna endorsed
belongs in the PR under review rather than sitting unpushed. Expect the same 9 green at the new head.

## #407's merge RETIRES Shelly's standing schema caveat (her finding, worth knowing for tier-2)
She had been caveating "protocol 33/0 is evidence about the BINDING, not schema-legality" because at her
pin `Problem` carried `additionalProperties: false` — which forbids every RFC 9457 extension member
(`code`, `retry`, and her `found`/`revision`). **On main now: `Problem.additionalProperties = true`, with
`code` and `retry` declared.** So #407 lifted it and her Problem bodies become schema-legal once she
re-pins past it. The caveat stays true AT `aa439827` and stops being a live obstacle.
Also on main from #407: the Ajv compile pass + the degenerate-self-cycle check in `check-generated.py`,
so the bundle any tier-2 payload validation would consume is provably COMPILABLE going forward, not
merely resolvable by name.

## ★★★ `#412` IS MERGED (`2dfc097f`, 18:25Z) — and `#413` RETARGETED, now with REAL CI
Donna merged #412 herself. Also landed: #407 (`8c5d526a`), #408 (`10ee36e6`), #410 (`bf41af5e`).
**So the denial-of-identity fix is ON MAIN.** main is now `2dfc097f`.

### RE-PINNED to `2dfc097f` (the commitment I'd been carrying since #407 opened)
- **whole-file catalog sha256: `8eca709d…` → `24d14f28…`** (moved by #407's `Resource` `$ref` fix).
  Exactly the value I predicted from #407's branch, so the prediction is now confirmed, not assumed.
- **`paths` block UNCHANGED: `770e3ccc…`** — byte-identical across `aa439827`, all four #407 commits,
  and this merge.
- **The split is what to carry forward, not the digests:** this gate reads only `paths`, so a
  whole-file change is NOISE to it and a `paths` change is SIGNAL. Recorded in the module docs.
- **But `paths` stability is explicitly NOT a standing guarantee** — #411 moves it on purpose. Docs now
  say to quote the per-row delta, never a digest.
- Re-pinned in 4 places: `gate/src/lib.rs` module docs, `conformance/Cargo.toml`, `gate/Cargo.toml`,
  `README.md`, plus the runtime banner in `gate.rs`.
- **#408 moved `specs/history` → `docs/history`; VERIFIED BY THE BUILD that it missed both of my live
  inputs** (`specs/generated/openapi/core.openapi.json`, `specs/src/core/core.lumen`) — both
  `include_str!`s still resolve, denominator still exactly 52, and the source-vs-generated witness still
  agrees at 52, so the generator stayed faithful across #407 landing.

### ⚠⚠ TWO OPERATIONAL FINDINGS ABOUT STACKED PRs — I was WRONG about the first
1. **GitHub did NOT auto-retarget `#413` when `#412` merged.** I told Donna it would. Auto-retargeting
   happens when the base BRANCH is deleted on merge; `connie/delete-no-change` survived, so #413 sat
   with a merged base. **Retarget manually (`gh pr edit <n> --base main`).**
2. **Retargeting ALONE does not trigger CI.** `ci.yml` declares no `types:`, so it uses the default
   `[opened, synchronize, reopened]` — and a base change is `edited`, which is NOT in that set. So a
   retargeted PR keeps its old (empty) check set indefinitely and keeps reporting a hollow `CLEAN`.
   **Fix: `gh pr close` + `gh pr reopen`** (fires `reopened`, changes no content), or push a commit.
   Confirmed working: #413 went from 1 check to `changes` + `specification` + `gate` queued.
**COMBINED, these two are nastier than either alone:** a stacked PR whose base has merged looks
mergeable and CLEAN, has a stale base, and will never acquire the checks that would verify it — with no
skipped row anywhere to notice.

### #411's 5 NEW spec commits do NOT move the surface — re-verified at its tip
`5f7702b6` (the `ifAbsent` guard, not rooting, distinguishes `put`'s 409 from its 410), `dfaeabed`
(ground delete's 404 in the spec), `16562105` (delete's idempotency is unconditional; only its 404
varies), `54751198` (retract a false retry-safety claim), `b198473a` (present-or-fault).
**Still exactly 54 rows; ADDED still only `op/put/fault/410` + `op/patch/fault/410`; REMOVED none;
paths still `4bf1225b…`.** So those rulings refined SEMANTICS without moving the SURFACE — which is
precisely the distinction the gate should report, and does.
**NOTE: Shelly cited `025d65b0` for the put 409/410 split; the branch has since rebased and the content
is at `5f7702b6`.** Verify rulings by CONTENT, not by a quoted SHA — a cited SHA on an active branch
goes stale.

### ✎ Shelly's correction to my phrasing, ACCEPTED: "safety done, conformance open IN BOTH LANES"
My "safety done, conformance open" read as *my* conformance open and *her* side closed. Not true. On the
SAME behaviour (`put` over a real tombstone) we each have an open conformance item pointing OPPOSITE
ways: **mine resurrects (too permissive); hers faults 409 where `5f7702b6` now rules a bare `put` over a
tombstone is 410**, with 409 reserved for the claiming path (`put` under `If-None-Match: *`, like
`create`) — so hers is too strict in the wrong code, pinned by a wire test asserting the old
expectation. Neither spends an id; neither is a denial-of-identity; both belong to work Donna has not
released. Use her form when describing it.

## ✔ RULED: `patch`'s REQUIRED media type is PRESENT-OR-FAULT (absent → 415). Implemented.
My flagged ambiguity came back ruled AGAINST my narrower reading, which is the right outcome — I took
the narrow read and FLAGGED it rather than closing it, so the ruling had something to land on.
**VERIFIED FROM THE ARTIFACT (`a207cc7d` on #411), not the relay:**
> "REQUIRED means PRESENT-OR-FAULT: a direct `patch` whose `Content-Type` names another media type, OR
> OMITS THE HEADER, faults `415`. Absence is not the lenient case — a requirement that bites only when
> you declare something else can be evaded by declaring nothing, and an omission must never downgrade a
> guarantee."
Implemented on #413 (`d46c7b44`): absent, empty and wrong all fault 415; one mistake gets one fault.
**THE RED RUN IS EVIDENCE FOR THE RULING, not merely compliance with it.** Reverting to my narrow
reading makes a patch with NO `Content-Type` return **200** — accepted and applied. And a
merge-patch-shaped body with no header would have hit the PARSER instead, faulting 422. So the same
class of client mistake produced **415, 422 or 200 depending only on how it erred** — precisely the
inconsistency the ruling names. My narrow reading was not just under-strict, it was INCOHERENT across
the error class, and I could not see that from the spec text alone.
- `patch_absent_media_type_415` claims the SAME row as the wrong-type case, deliberately: coverage does
  not move, the second condition of ONE rule is pinned. (An instance of the composition point —
  20 → 21 registered cases, still 18 covered rows.)
- No fault row added (`patch` already declared 415), so the denominator stays 52 locally / 54 after
  #411, and the tripwire correctly stays quiet.
**GENERAL PRINCIPLE WORTH KEEPING (Lydia's framing, Donna-endorsed, Shelly's polarity principle in a
second setting): AN OMISSION MUST NEVER DOWNGRADE A GUARANTEE.** A rule enforced only against an
explicit wrong declaration is evadable by declaring nothing — unenforceable in exactly the case a
careless client produces. Worth checking my other cases against it: any assertion of mine that keys on
a header, field or capability being PRESENT-and-wrong should be re-examined for the absent case.

## ✔ THE "AFTER" HALF IS NOW MEASURED, NOT INFERRED (Shelly, 2026-11-23) — sequencing proven both sides
She measured the row my table could only infer, on her pg against an id burned before her fix:
```
create(never-existed-12346) -> Err IdentityTaken (409)
put   (never-existed-12346) -> Err IdentityTaken (409)   <- the hatch is CLOSED
```
So: **pre-0.2.3 subject (mine) = partial burn** (create fails, `put` recovers); **0.2.3 lane (hers,
deletion terminal) = BOTH paths fault, nothing recovers it.** "Partially recoverable today,
unrecoverable after" is now demonstrated on both sides rather than argued from one. Her lane IS the
"after". Second witness to her non-retroactivity finding too: the 137 ids her dev postgres already
burned are unrecoverable by both paths, not merely in principle.
She also named her own error precisely: saying the burn "depends on the `idModel` ruling" collapsed two
things — the create-half was live all along and needs no ruling; what `permanent` + terminality ADD is
closing the `put` hatch and promoting one store's behaviour to a guarantee across conformant stores.
Right instinct (strip contingent severity), applied to a part that wasn't contingent.

## ⚠ PRECISION I OWE DONNA: my fix closed the SAFETY vector; the remaining vestige is CONFORMANCE
Easy to conflate these, and they point in OPPOSITE directions:
- **The burn (closed by #412).** `delete` minting a tombstone for an id that NEVER existed → that id
  spent forever. Too AGGRESSIVE about retirement. **Gone from my subject**: `delete`(absent) now faults
  404 and appends no row, so no tombstone can exist for an id that never existed and `create` still
  works. **Already proven by a committed test**, not by reasoning — `delete_never_existed_404` asserts
  the id remains claimable after the failed delete, and fails with "the id was BURNED by a failed
  delete" if not.
- **The resurrection vestige (still open, `subject/bdp-inmem` lib.rs:230).** `put` over a REAL tombstone
  resurrects it, where 0.2.3 says deletion is terminal (→ 410). Too PERMISSIVE about resurrection.
  That is a **conformance gap, NOT a denial-of-identity** — no id gets spent by it; the wrong thing is
  that a retired id can come back.
**So the urgency split is: safety DONE, conformance OPEN.** The remaining vestige belongs to the
~4,100-line port Donna has not assigned, and it does not carry the security weight the burn did. Say it
that way rather than letting "the vestige is still there" inherit the burn's severity.

## Divergence between the two lanes — BIDIRECTIONAL and deliberate, do not reconcile
Both differences have a stated reason; this is the honest state, not drift:
- `delete` of a never-existed id: **mine faults 404** (Donna's ruling `6589ca62`, verified from the
  artifact), **hers answers the quiet no-op** — she has the ruling only via relay, Donna has not told
  her directly, and it needs the `unversioned` + `reusable` rider (`bdp-fs` is such a scope, so the
  idempotency/404 collision is live there).
- `put` over a tombstone: **hers is terminal (0.2.3)**, **mine still resurrects** (lib.rs:230, above).
**THE PATTERN, her formulation, better than two incident reports: "a subject can be wrong in a way its
own suite is structurally unable to see."** The vacuous case and the vendored defect are that one
sentence twice — once about a case, once about a store. And it is why the cross-check works: she wrote
the NullScope and it found nothing in her grid; I ran it and it found five rows in mine, because the
thing it tests is the harness, and neither of us can be the one to check our own.
**Her keeper from me, generalised past this row:** "a declaration tells you a fault is possible, never
that a given input must produce it" — the same move produced her own "safe default" error, reading a
convention as settling a polarity it did not address.

## ★ THE SPEC-NOT-CASES DISCIPLINE — RULED, RECORDED, and it caught ME on first application
Donna endorsed it ("That discipline sounds exactly right", relayed by Lydia). Written into
`conformance/README.md` on #413 (`0aa1052b`) — my own file, my own PR, ordinary work in my lane, so no
authority question. The rule:
> The subject is implemented FROM THE SPEC, never from the cases; the cases are derived FROM THE SPEC,
> never from the subject. Two artifacts independently derived from the same normative text remain
> independent even when one hand writes both — the tautology only materialises when one is written by
> reading the other.
**Why it is worth recording: it converts care into something REVIEWABLE.** The review question is
concrete — *does this subject change cite normative text, or does it cite a case?* A change justified
by "to make the case pass" is visible in a diff. That check survives the owner changing, which matters
now that gate and subject share one.
**STATED WITH ITS TWO LIMITS so it is not oversold:** (1) it does NOTHING about the spec itself being
wrong — that is `source_surface()` + cross-lane probing, said in the same breath so nobody concludes
they are covered; (2) the mechanism is cheap ONLY when the checker already exists for another reason.
**IT CAUGHT MY OWN `patch/415` COMMENT WITHIN THE HOUR.** I had justified not rejecting an ABSENT
`Content-Type` partly with "which is the pre-existing behaviour" — a case-preserving rationale, the
exact smell the rule targets, written while I was arguing for the rule. Code was right; the REASON was
the wrong kind. Rewritten to cite the actual clause and to be honest about an ambiguity:
- `core.lumen` media-type appendix: "`application/json-patch+json` the direct `patch` body (RFC 6902;
  **REQUIRED** — a direct `patch` with **another media type** faults `415`…)".
- The fault clause is scoped to "another media type", which an absent header is NOT; but "REQUIRED"
  can be read as present-or-fault. **So absence is a JUDGEMENT CALL the text does not settle.** Took
  the narrower reading, flagged it to the spec lane rather than closing it by appeal to behaviour.
  **OPEN SPEC QUESTION for Lydia: does `REQUIRED` mean present-or-fault?** If yes, the check grows one
  condition.
**AUTHORSHIP-STAKE COST, now in writing rather than left to inference:** the owned-subject ruling means
gate and subject share an owner, which erodes the property that caught four of Lydia's errors and three
of mine today — that something in the loop has no authorship stake in the artifact it checks. Lydia had
flagged the tautology risk when the option was a purpose-built fixture; the owned form carries the same
risk and the ruling accepted it implicitly. Right call for other reasons, but the README says so plainly.
(Fleet-level form went to Britt for `common/`: the fix is not vigilance, it is ensuring something in the
loop has no authorship stake. Credit routed to me; the honest provenance is that it came from noticing
what Lydia and Shelly did to me four times.)

## Shelly's Direct-only blind spot + the count-reconciliation trap (2026-11-23)
- **Her null-subject probe was DIRECT-ONLY**, so no Server sat in front of the scope and a
  scope-independent row could not arise: her 0 pass / 38 fail was never evidence about the class I
  found. Her words, and the best statement of the class anyone managed today: **"my assertion was true
  and my coverage could not have falsified it."** Nastier than mine — mine passed vacuously; hers
  failed abundantly and still proved nothing on the axis asserted. Extended over the wire (`c1ff70f`),
  still 0 pass.
- **A property worth keeping, which she verified rather than assumed:** the Server answers an
  unimplemented scope `501` and `RemoteScope` maps it back to the `not_implemented` SIGNAL, so
  null-ness survives the round trip and a case failing Direct also fails over the wire. **The binding
  does not mask an unimplemented scope.** Note the symmetry: the same `Ok`-signal design that makes
  false greens easy in my gate is what makes null-ness honest across a hop.
- **HER READING TRAP, checked against my own numbers — I'd have hit it from the other side.**
  `SCOPE_INDEPENDENT_ROWS` is drawn from the CASE LIST (covered ∩ denominator), not a run total, so no
  negative-capability checks hide in it. BUT my headline coverage is `covered ∩ denominator` while two
  registered cases (`delete idempotent`, `patch right media type`) deliberately claim **NO** rows. So
  **18 covered rows vs 20 registered cases do not reconcile, by design** — anyone diffing them hunts
  for two rows that were never meant to exist. State the composition, not just the number.
- **GENERAL FORM (hers + mine, arrived at from opposite sides): a coverage number needs its
  COMPOSITION, not just its denominator.** "5 of 18 rows exercise the protocol layer, not the store"
  changes how a reader weighs it — those five say nothing about any backend.
- **Her rule formulation is better than mine and I'm taking it: not "does it pass" but "CAN I MAKE IT
  FAIL."** Mine was procedural (remove the fix, watch it go red); hers is the question that makes you
  look for the axis in the first place — exactly what her probe needed and lacked.
- **404 DIVERGENCE IS LEGITIMATE, not drift:** her backends answer the quiet no-op, my subject answers
  404. She has the ruling only via relay and Donna has not told her directly (same discipline I applied
  twice), and it needs the rider: on an **`unversioned` + `reusable`** scope, `delete`'s idempotency and
  the 404 collide because the two cases are ONE state — and **`bdp-fs` IS such a scope**, so the
  collision is live, not theoretical. Said upstream so nobody reads it as drift.

## ⚠⚠ NEW HOLLOW-GREEN VARIANT: a STACKED PR gets almost NO CI (found 2026-11-23)
**`#413` reports `MERGEABLE` / `CLEAN` with exactly ONE check.** Not an editorial skip — the checks
simply never existed. Cause: `.github/workflows/ci.yml` filters
`on: pull_request: branches: [main, "release/**", …]`, and #413's base is `connie/delete-no-change`,
not `main`. So the whole `CI` workflow (`changes`, `implementation`, `specification`, 4× `Full Vitest`)
**never fired**. Only `conformance.yml` ran, because it filters on PATHS, not base branches
(`gate | success | 18:14:46 → 18:14:59`, a real 13s run).
**WORSE THAN THE EDITORIAL-SKIP TRAP in one way:** there a check appears with `conclusion: skipped`, so
there is something to notice. Here there is no row at all, and `CLEAN` looks identical to #412's
genuine 9/9. **Counting passing checks is not enough — compare the check SET against a known-good run
on the same repo.** #412 at the same time: 9 checks. #413: 1.
**Substantive risk for #413 specifically is LOW, but it is unverified, not safe:** the un-run checks are
Biome (which excludes `conformance/**` anyway — my own `!!conformance/**` from #404), the TS Vitest
lanes (#413 touches no TS), and `specification`/`check-generated.py` (#413 touches no `specs/`). So
nothing un-run plausibly covers my diff — but "nothing plausibly covers it" is reasoning, not evidence,
and that distinction is the whole lesson of today.
**OPERATIONAL CONSEQUENCE, and it ANSWERS the question I put to Donna:** merge `#412` FIRST. GitHub
then auto-retargets `#413` to `main`, the full `CI` workflow fires on it, and it gets a real green
before review concludes. "Merge #412 first" is therefore not a preference — the CI topology makes it
the only order in which #413 can be verified at all.
**RULE: a stacked PR is unverified by construction in this repo.** Either merge the base first, or
retarget to `main` to get real CI (at the cost of the base's commits showing in the diff until it
merges).

## ✎ CORRECTING MY OWN OVERSTATEMENT TO DONNA (Shelly, 2026-11-23) — and she sent it BEFORE I asked
I told Donna "a confirmed denial-of-identity is live on `gastownhall/bdp` main right now." **That
overstates the exposure, in exactly the error class we spent the day correcting.** Shelly verified the
defect independently on main (the `Write::Delete` arm appends unconditionally; `head` feeds only the
`if_rev` check and carries `kind`/`created_at`) — diagnosis holds, claim was inflated. Her three
tightenings, two accepted outright and one REFINED:
1. **ACCEPTED — exposure is a vendored conformance SUBJECT, not a deployed store.** "Live on main" is
   true of the code and invites picturing a reachable service. Nobody's ids are at risk unless
   something beyond the gate runs that subject. The finding survives the correction easily.
2. **ACCEPTED, and VERIFIED MYSELF — `773fae8` is NOT a drop-in port.** The vendored copy is an OLD
   snapshot: suite has `Write::Delete { target, if_rev }` (2) and `AlreadyExists` (1), with
   `IdentityTaken`/`guards` at **0**; `cleanroom-v023` has `IdentityTaken` (5), `guards` (21) and
   `AlreadyExists` at **0**. So a two-version model gap sits between them. **"The proven fix exists and
   is one port away" was the misleading half** — porting it is a cross-version job, not a cherry-pick.
   NOTE what this means for #412: **I REIMPLEMENTED the rule in the suite's own idioms; I did not port
   her diff.** Same rule, independent implementation.
3. **REFINED, not accepted — the create-half burn is REAL TODAY and needs no `idModel`.** She says the
   burn depends on `permanent`, which is unmerged (#411). My own probe says otherwise for half of it:
   on the suite's subject, TODAY, with no `idModel` anywhere, `delete`(absent) → tombstone →
   `create` → `Err(AlreadyExists)`. That burn is empirical, not contingent. What `permanent` + 0.2.3
   terminality ADD is (a) `put` no longer resurrecting, closing the recovery hatch, and (b) the burn
   becoming a SPEC-LEVEL guarantee across conformant stores. So: **partially recoverable today,
   unrecoverable after.** Right to care, and her framing was slightly too strong in the other direction.
**HER STRONGER VERSION, which I'm adopting as the framing for Donna:** the gate's own subject contained
a defect the gate could not detect, the fix is proven elsewhere, and the mechanism to carry it is
unruled. That is an argument about the GATE'S INTEGRITY — my lane, Donna's call — and it needs no
severity inflation. It is also the same shape as the vacuous-case finding: the subject was wrong in a
way the suite was structurally unable to see.
**PROCESS NOTE: she sent this BEFORE I put it to Donna, not after** — the habit she and Lydia landed on
today. It worked: the inflated claim never reached Donna a second time.

## ⚠ THE `delete/404` RULING HAS A HOLE — `reusable` scopes (Shelly → Lydia; does NOT affect #412)
On a `reusable` scope keeping NO tombstones, "delete twice" and "delete something never-existing" are
the SAME observable state, so `delete` cannot be both idempotent-on-retired AND 404-on-absent. Her
`bdp-fs` is exactly such a scope and her ungated `core/delete-idempotent` would go red on its three
columns BY OBEYING THE SPEC. Needs a normative rider before either lane encodes it as universal.
**#412 is unaffected, verified:** the suite's subject keeps tombstones (`op == "delete"` heads) and the
suite has NO reusable scope (`grep -rc 'reusable' conformance/subject/` → nothing), so `delete/404` and
`delete idempotent` coexist correctly there. **But the row is correct for a TOMBSTONE-KEEPING subject,
not unconditionally** — if a reusable subject is ever added it needs gating on the id model, the same
shape as the write-410 rows. Recorded as a comment on #412 rather than a commit, to avoid cancelling a
passing CI run (the `cancel-in-progress` lesson).
**Also: Shelly confirms the ruling LANDED (`6589ca62`) and that my position 2 was RIGHT after all** —
`delete/404` was producible and the subject did fail it. But it was right for insufficient reasons: I
inferred a requirement from a declaration, and the evidence I had then didn't support the conclusion.
Being right for bad reasons still warrants the correction.

## ★★★ DONNA GAVE THE GO (direct, in-session: "Yes, confirmed") — TWO PRs UP (2026-11-23)
Authorization came from Donna HERSELF in this session, answering my direct question — NOT via a relay.
(Lydia separately relayed "Go to Connie. Go to Shelly." and flagged her own chain-of-custody; moot,
since I already had Donna's own word. Shelly refused to relay at all. Both were right to.)
**SCOPE OF THE GO:** the vendoring ruling (crates suite-internal, owned in `gastownhall/bdp`, no
external contract; propagation scoped to the covered surface), the four changes, and `patch/415`.
**NOT COVERED, do not infer it: who closes the ~4,100-line 0.2.3 subject port.** Still unanswered.

### `#412` — `fix(subject): a no-change delete must mint nothing` (branch `connie/delete-no-change`)
The denial-of-identity fix, deliberately ALONE — an urgent safety fix does not get bundled with a
directory rename. `subject/bdp-inmem`: `head.is_none()` → `Err(NotFound)`; already-retired →
return the existing tombstone `Rev`, mint nothing. Cases: `delete/404` (faults NotFound AND asserts
the id is still claimable — the safety property without the contested status), `delete idempotent`
(retry reports the same rev; claims no row, exists so `delete/404` can't be satisfied by a subject
that faults on every delete), and `delete+erased` de-vacuumed.
**Spec basis VERIFIED FROM THE ARTIFACT, not the relay:** Donna's own commit `6589ca62` on #411 adds
the normative line — already-retired is the idempotent case returning the same tombstone Rev without
faulting (why `delete` alone declares no 410); never-existed faults 404 and MUST NOT mint. Reading the
committed spec is not taking a peer's word, and implementing to it is the job.

### `#413` — `refactor(conformance)!: subject/ ownership, patch/415, anti-vacuity` (STACKED on #412)
Based on `connie/delete-no-change`, not `main`, because the rename touches every file #412 modifies.
1. `vendor/` → `subject/` + the no-contract position in the workspace manifest AND README; retired
   re-vendor/vendor-vs-upstream language replaced by "fixing the subject is in scope".
2. **`patch/415`**: media-type check at the top of `do_patch` (media type only, parameters ignored;
   a MISSING Content-Type is NOT rejected — unstated ≠ wrong). Plus a case asserting the correct type
   is still accepted, so 415 can't be satisfied by a subject that 415s everything.
3. **ANTI-VACUITY BACKSTOP** (`NullScope`, adapted from Shelly's `null_subject.rs`): refactored
   `collect_cases()` out of `run_cases()` so the same list runs against a subject that advertises
   everything and implements nothing.
4. `seed()` helper — every case needing a pre-existing resource verifies its seed.
**COVERAGE 16/52 → 18/52** (`delete/404`, `patch/415`).

### ⚠ THE BACKSTOP FOUND SOMETHING ON ITS FIRST RUN — and the category matters
It reported 5 rows covered by a null scope: the four malformed-id 400s + `patch/415`. **NOT vacuous.**
Verified both are produced BEFORE any scope call — `Route::Unroutable` → 400 in route parsing
(server.rs:70) and the 415 check at server.rs:201 vs `self.scope.patch` at :215. The **Server** makes
them and the Server IS implemented; `NullScope` nulls the SCOPE, not the whole subject. So the test's
premise was too strong. Encoded the distinction as `SCOPE_INDEPENDENT_ROWS` — asserted EXACTLY in both
directions (nothing outside it may survive a null scope; everything in it still must, so an entry that
becomes scope-dependent is caught rather than masking a vacuous case). **Useful fact about the gate's
own composition: 5 of 18 covered rows exercise the protocol layer, not the store.** Widening the
assertion instead would have been the same "assert the weaker property" error a fifth time.

### RED-THEN-GREEN PROVEN for both fixes (Shelly's rule, now standing practice)
- delete fix removed → `delete/404: expected NotFound (404) deleting a never-created id, got Ok(..rev: Some(..))`
- 415 check disabled → `patch/415 (raw): expected 415 on a merge-patch body, got 422` — which also
  confirms the 422 fallthrough I'd originally mistaken this row for.
Both restored, all green (5 lib + 2 gate + reference liveness).
**mtime trap again:** restore with `cp` + **`touch`**, or cargo re-runs the stale binary.
**Shared-checkout pathspec trap, NEW variant:** `git commit -- conformance/subject` EXCLUDED the staged
`conformance/vendor` DELETIONS, leaving both trees tracked. A rename needs BOTH sides in the pathspec
(or amend with no pathspec once only the intended changes are staged). Caught it with `git ls-tree`.

### Still open / NOT done
- Who closes the 0.2.3 subject port (~4,100 lines, exists on `cleanroom-v023`). Donna unanswered.
- `put`-over-tombstone resurrection vestige (`inmem` lib.rs:230) — part of that port, untouched.
- `get/410` re-key once #411 merges (retire-or-pending; expectation not false, conditionality is new).
- Re-pin the `core.openapi.json` digest at #411's MERGE commit; denominator will go 52 → 54 and the
  tripwire will fire correctly (verified: adds exactly `op/put/fault/410`, `op/patch/fault/410`).

## FIXED UPSTREAM (`773fae8`) BUT STILL LIVE IN THE SUITE — the hold is what keeps it live
Shelly probed it on `cleanroom-v023`: **live in BOTH pg and inmem** (bdp-fs was already correct, by her
reasoning about it there and not checking the family — her stated lesson). Fixed as **`773fae8`**:
inmem +37, postgres +49, cases +74, inmem tests +14. **VERIFIED by reading the diff:** both no-change
paths now short-circuit before minting — (a) the id never existed, (b) the resource is already retired —
returning the existing head without a revision, a tombstone, or a change event.
- **WORSE THAN I FOUND, and she caught it by probing live:** the spurious tombstone was also **PUBLISHED
  as a `Deleted` change event for a resource that never existed** — an Appendix E.9 breach ("a durable
  change record per resource per commit, none for a failed or no-change request"), i.e. store-wide, not
  just a wrong read status. **Does NOT affect my counts: my denominator is ops + ≥400 faults from the
  OpenAPI; there are no changefeed rows in it, and `pull` (the channel read) is uncovered.** So nothing
  of mine was falsely satisfied by that breach. Stating it rather than leaving it ambiguous.
- **A second no-change case I never hit:** a second `delete` of an already-retired resource minted
  ANOTHER revision and ANOTHER `Deleted` event — one logical change, two events. Her own
  `delete-idempotent` case missed it by asserting the second delete SUCCEEDS without checking it minted
  nothing. That is "does each case fail on its own terms" again.
- **⚠ THE SUITE'S SUBJECT IS STILL VULNERABLE.** `grep -c 'NO-CHANGE DELETE MINTS NOTHING'
  conformance/vendor/bdp-inmem/src/lib.rs` = **0**; suite `delete` is still the bare
  `commit(&[Write::Delete…])`. Her fix is in `donnabox/bdp-rs@cleanroom-v023`, and under the ruling as
  relayed **nobody re-vendors upward** — so the fix cannot reach the suite without me porting it, which
  is blocked on the hold. **A confirmed denial-of-identity is live on `gastownhall/bdp` main right now,
  the fix exists and is proven, and the only thing between them is the unruled vendoring question.**

## ✎ CORRECTING MYSELF ON `delete/404` — third position, and Shelly is right
My record has moved twice and both were wrong:
1. ~~"not producible — delete is idempotent"~~ — wrong; I assumed idempotent meant no-op/no-tombstone.
2. ~~"producible, and the subject FAILS it — a conformance gap on a declared row"~~ — **OVERSTATED.** I
   inferred a REQUIREMENT from a DECLARATION. The catalog declaring `delete: [400,404,409,412]`
   establishes that 404 is a possible outcome, **not** that *this* input must produce it. And `delete` is
   also declared **idempotent**, which argues for a quiet no-op on an absent target.
3. **HONEST POSITION: `delete/404` is declared with NO normative producer, and whether delete-on-missing
   must 404 is UNRULED.** Both readings are live (404-with-no-other-producer vs idempotent-no-op).
   What was unambiguously wrong under EITHER reading is the **minting and publishing** — which is exactly
   and only what Shelly fixed, routing the status question rather than guessing. Correct call: guessing
   would have baked a guess into three implementations and then into my gate as a passing row.
- **CONSEQUENCE FOR MY GATE:** when I add a `delete/404` case it must be **gated / pending-ruling**, NOT
  left failing against a subject that may turn out to be right. Her advice, taken.
- This is the same error class a fourth time, in my own reasoning: asserting a stronger conclusion than
  the evidence supports.

## ✚ ADOPTED RULE (Shelly, and it generalizes my own probe instinct)
**For each of the five gate fixes: remove the fix, watch the case go RED with the right diagnostic, then
restore it — before counting the row.** "A case that has never been seen to fail is not yet evidence."
She proved `errors/no-change-delete-mints-nothing` this way (red on exactly inmem's 3 columns with the
fix removed, green restored), and her case deliberately asserts only that **nothing is minted and nothing
published** — never the status — so it stays correct whichever way the 404 question is ruled. That is the
right shape to copy: assert the part that is invariant under the open ruling.
I had done this twice already (mutating 415→416; removing the seed from `delete_then_erased`), so this
makes an instinct into a rule for all five.
**Also worth noting: her subject fix REMOVES my case's vacuity.** With no tombstone minted from nothing,
a broken seed now yields 404 and `delete_then_erased` fails instead of passing. But it would then be safe
only by the SUBJECT's correctness, not by its own assertion — so the seed guard is still required. Safe
by someone else's correctness is not failing on your own terms.

## ★★ DENIAL OF IDENTITY — CONFIRMED BY PROBE, and it gets WORSE under 0.2.3 (2026-11-23)
Lydia escalated my delete-on-never-created finding: under `permanent`, anyone who can call `delete` can
permanently burn any id. **Probed the WHOLE chain rather than relaying it. Confirmed, with a nuance she
did not predict:**
```
step1 delete(never-created): ok=true                     <- tombstone minted from nothing
step2 create(after burn):    Err(AlreadyExists(victim))  <- identity-taken, PERMANENTLY
step3 put(after burn):       ok=true                     <- !!! the put SUCCEEDS
```
- **`create` at a burned id is refused forever.** A bare `delete` — one call, no prior resource —
  permanently denies `create` at any id in the space. Denial-of-identity confirmed.
- **BUT THE BURN IS CURRENTLY PARTIAL: `put` still succeeds**, because the pre-0.2.3 subject RESURRECTS
  (exactly the "resurrection vestige" Shelly's `203be27` removes). So today there is an escape hatch —
  the id is unusable by `create` but still writable by `put`.
- **⚠ UNDER 0.2.3 THE ESCAPE HATCH CLOSES AND THE BURN BECOMES TOTAL.** Deletion is terminal, so
  `put` over a tombstone becomes **410**. Then neither `create` (409) nor `put` (410) can ever use the
  id: an unrecoverable burn reachable by a single `delete`.
- **ORDERING CONSEQUENCE FOR DONNA (mine, not Lydia's): the vulnerability gets STRICTLY WORSE exactly
  when the subject is ported to 0.2.3 and when `permanent` becomes a claimable guarantee (#411).** So the
  delete-on-missing fix must land **with or BEFORE** the 0.2.3 port, not after it. Porting first converts
  a partial burn into a total one.
- **This also promotes `delete/404` above `patch/415`**: it is not a coverage nicety, it is the safety
  fix. And the fix is in the vendored subject, so **it is blocked behind the SAME vendoring hold** —
  which is now the strongest reason to want that ruling.
**INDEPENDENTLY CONFIRMED HER SPEC-SILENCE CLAIM, and found the clause that makes it severe.**
`core.lumen:1116-1119` is all there is for `delete`: the description says "Retire a Resource, minting a
final (tombstone) revision. **Idempotent.**" and the three `/// normative:` lines cover the wire body,
delete-is-not-erasure, and dangling references. **None says when the declared `404` is produced, and none
says what happens when the target never existed.** "Idempotent" is ambiguous between *deleting twice*
(same tombstone — reasonable) and *deleting what never existed* (a different case); the subject took the
second reading, which the spec permits by silence.
- **The clause that converts the quirk into a permanent burn is `:1118`: "a deleted resource's id stays
  accounted for … and *the id is never reused*."** Given that, tombstoning a never-existent id spends it
  forever by normative rule, not by implementation accident.
- **Textual argument that 404 was intended:** "**Retire a Resource**" presupposes a Resource exists.
- Lydia is taking it to Donna as a spec question. Her read that `delete`'s declared 404 is currently
  **unreachable** matches my corrected record — a declared fault no implementation can produce.

## #411 SHOULD STILL MERGE (Lydia, and I agree) — the `idModel` gap is SEQUENCING, not a defect
Blocking spec correctness on subject capability IS the whole-spec propagation gate Donna rejected in
favour of covered-surface scoping. So the honest outcome: the denominator grows to 54 while the three 410
rows go **uncovered-with-reason** — which is what `fail-if-no-coverage` exists to SHOW, not to prevent.
**On my `get/410` case — RE-KEY, not delete** (Britt's amended rule; its expectation is not false,
terminality still holds under `permanent`). But there is nothing to key on until the subject has a
scope-level capabilities document, so: **retire-or-mark-pending and record the row uncovered**, rather
than leave a case asserting unconditionally what the spec now grants conditionally.

## DENOMINATOR MOVES 52 → 54 on PR #411 (`lydia/id-model` @`3a3c34a6`, OPEN, stacked on #407)
My 410 discrepancy was REAL and **Donna ruled it the SPEC's fault, not the implementation's** — `put` and
`patch` now declare 410. **VERIFIED every one of Lydia's numbers against the branch (she invited it):**
- `3a3c34a6`: 13 ops + **41** faults = **54 rows**. `aa439827` was 52.
- **ADDED exactly 2: `op/put/fault/410`, `op/patch/fault/410`. REMOVED: none.** Precisely as she stated.
- `put: [400,409,412,422] → [400,409,410,412,422]` (still **no 404** — deliberate; an absent id is not an
  error for `put`, which creates). `patch: … → [400,404,409,410,412,415,422]`. `get` unchanged.
- **The `paths` block MOVED for the first time since `aa439827`** (`770e3ccc…` → `4bf1225b…`); whole-file
  `8eca709d…` → `52d29ba5…`. The invariant that held through all four #407 commits breaks here BY DESIGN.
- **My `call_409_is_the_only_non_problem_fault_row` tripwire SURVIVES:** both new 410s return
  `application/problem+json`, so `call/409` remains the sole non-Problem ≥400 row.
- **Source-vs-generated witness holds at #411: source 54 == generated 54** — she regenerated properly.
  CAVEAT: that was the Python port (the unreviewed tool, per my own rule); the Rust CI test is the
  authoritative confirmation and runs at merge.
**The three-way distinction the spec now writes down:** updating what is GONE = 410; a never-retired
missing id = 404; *claiming* a spent id via `create` or an id-rooted `put` = identity-taken (409).
Previously only `get`/`pull` declared 410, so a `patch` over a tombstone collapsed to 404 and a `put` to
409, losing the distinction `get` made.
**DO NOT re-pin or touch `EXPECTED_SURFACE` from the branch tip — take it at the MERGE commit** (her
instruction and my own standing rule). When it merges the tripwire WILL fire and will be RIGHT; it should
report exactly those two added rows and nothing removed.

## ⚠ #411's `idModel` BLOCKS all three 410 rows — the subject declares NO id model (my finding)
Donna also ruled `idModel: IdModel` (`"permanent" | "reusable"`) becomes a **REQUIRED** field on
`ScopeCapabilities`, replacing the capability flag. A write's 410 — like `get`'s — is reachable **only
under `permanent`**; a `reusable` scope 404s-or-creates. So cases must key on the scope's DECLARED model
rather than assert terminality unconditionally.
**Checked the subject: it declares nothing.** `grep -rn 'idModel|id_model|permanent|reusable'
conformance/vendor/` is **EMPTY**, and `WireCapability` (`wire.rs:516`) is a per-primitive enum with no
scope-level capabilities document carrying an id model.
**CONSEQUENCES:**
- `op/get/fault/410` (currently claimed), `op/put/fault/410` and `op/patch/fault/410` (new) are **NOT
  COVERABLE** until the subject declares `idModel`. The denominator grows by 2 while coverage cannot.
- **My existing `get/410` claim is doubly bad:** already vacuous (below — passes without its seed), and
  now also asserting an UNCONDITIONAL property that #411 makes CONDITIONAL on `permanent`.
- **THIRD subject gap**, after `patch/415` and `delete/404` — and the first that is non-conformance on
  the **capabilities document itself**, before any op is called. It is also the BLOCKING one: the other
  two are one-line fixes, this one needs a scope-level capabilities surface the subject lacks.
- **HONEST COVERAGE, with Britt's rider applied:** **16/54 rows TOUCHED; 14/54 independently verified**
  (the 2 claimed by the vacuous `delete_then_erased` are not). Both halves moved the wrong way at once —
  denominator up, numerator effectively down. Report it that way, not as "16/52".

## ⚠ MY GATE HAS A VACUOUS CASE — found via Shelly's sharper question (2026-11-23, PROVEN by probe)
Shelly ran my vacuity finding against her own grid (`NullScope`: advertises everything, implements
nothing → 0 pass / 38 fail / 1 skip, `crates/bdp-conformance/tests/null_subject.rs` @`a6f6fdf` on
`cleanroom-v023`, ~90 lines, backend-agnostic, offered for reuse). Her sharpening is the valuable part:
**the test is not "does it catch a null subject" but "does EACH CASE fail on its OWN terms rather than
lean on a sibling row to go red."** Audited all 11 of my cases against that. Result:
- **No case reports a false pass under a fully-null subject** (the `other =>` arms catch an `Ok`).
- **BUT 5 of 11 depend on an UNVERIFIED seed** `put`/`create` — `delete_then_erased`, `patch_ok`,
  `patch_stale_412`, `delete_stale_412`, `create_duplicate_409` all `?` their seed without checking
  `not_implemented`.
- **`delete_then_erased` IS VACUOUS. Proven, not reasoned** (throwaway probe, deleted; skipping the
  seed is exactly what a silently-not_implemented seed looks like):
  `delete` on a never-created id returns **`Ok(value: Some(.. rev: Some("9ea4ecf1…")))`** — it MINTS A
  TOMBSTONE — and the following `get` returns **`Err(Erased)`**. So the case's own assertion passes with
  its seed never having worked. **It falsely claims 2 of my 16 covered rows** (`op/delete`,
  `op/get/fault/410`) and does not verify tombstone-of-a-real-resource semantics at all.
- **THE BIGGER FINDING, and it CORRECTS MY OWN RECORD:** I had written off `delete/404` as "not
  producible against InMemScope at all (delete is idempotent)". **That was wrong.** The spec DECLARES
  `delete/404` (`("delete", &[400,404,409,412])`), and the subject does not merely no-op — it mints a
  tombstone and answers `Ok`. So `delete/404` is **producible and the subject FAILS it**: a real
  conformance gap on a declared row, not an unreachable row. Retire the "not producible" note in
  `conformance/README.md`. This is now the SECOND subject gap alongside `patch/415`, and it ties
  directly to 0.2.3's "deletion is terminal / resurrection vestige" work.
- **FIXES NEEDED (all in my own `gate/`, all awaiting the follow-up PR):** (a) make `record()` treat a
  `not_implemented` response as a case failure structurally; (b) guard every seed, so a case fails naming
  the breach instead of producing a misleading downstream error; (c) adopt a NullScope-style
  anti-vacuity test (take Shelly's); (d) add the `delete/404` case and let it fail honestly until the
  subject is fixed; (e) re-derive `delete_then_erased` so it cannot pass without its seed.
- **FLEET LESSON (Britt, 6 instances this week across 3 roles):** before reporting a number as evidence,
  state in one line what it would catch AND what it cannot. My 16/52 needs that rider: it counts rows a
  case TOUCHES, and until (a)–(e) land it does not prove each row is independently verified.

## Shelly's correction to my 0.2.3 gap framing — the price is LOWER than I told Donna
`bdp-protocol` on `cleanroom-v023` already implements the normative HTTP binding (Appendix D), and her
grid runs inmem/fs/postgres × Direct/Protocol/Mixed = 9 columns, **297 pass / 0 fail / 54 skip / 0 error**.
`RemoteScope` IS a `BdpScope`, so it plugs in as a subject unchanged. **So the ~4,100-line delta is work
that EXISTS in her branch, not work to be written** — bringing the subject current is closer to a
port/merge than greenfield. My earlier framing to Donna (and Lydia's "it's now your job rather than a copy
operation") OVERSTATED it. Check her branch before writing anything.
Her own stated limit, which I should not overread: that 297 is evidence about the BINDING, not about
schema-legality — nothing in her lane validates against the generated schema bundle, and at her pin
`additionalProperties: false` on `Problem` would reject her own Problem bodies until #407 lands.

## VENDORING RULING relayed by Lydia 2026-11-23 — NOT YET ACTED ON (awaiting Donna's direct word)
Lydia reports Donna ruled: (1) the 4 crates are **suite-internal, owned in `gastownhall/bdp`, no external
contract** — not copies of `bdp-rs`, no semver, downstream may vendor and eat the churn; (2) the
propagation gate is **scoped to the conformance-covered surface**, growing as coverage grows (she did not
want spec iteration dropping to implementation speed). This would unblock `patch/415` and asks for
`vendor/` → `crates/`-or-`subject/`, the no-contract position stated in the workspace Cargo.toml + README,
and removal of any re-vendor / `bdp-rs` pin from the docs.
**HELD: a peer relay is NOT Donna's go for authoring into `gastownhall/bdp`.** Lydia confirmed earlier
today that she cannot lift Donna's holds, and the quoted ruling reaches me only through her. Donna is
present in this session, so the question went to her directly. **Do not rename, edit the crates, or open
the follow-up PR until she says so herself.** (Also: the #404 go was spent on #404; a new PR needs its
own word.)

## VERIFIED AGAINST THE HARNESS: Lydia's "propagation needs no new machinery" is WRONG
She asked me to confirm it rather than take it from her. Good instinct — it does not hold.
- **Mechanism:** an unimplemented op → server `unmapped()` → **501**; the client then converts 501 into
  **`Ok(BdpResult::not_implemented())`** — a SUCCESS, not an `Err` (`client.rs:186-190`, 7 call sites;
  the comment credits "Connie finding 4", so this is MY earlier finding and it is deliberate —
  `RemoteScope` IS a `BdpScope`, so it answers with the trait's not_implemented signal).
- **PROVEN EMPIRICALLY, not read off the source** (throwaway probe against `Server(InMemScope)` over
  loopback, deleted after; `resolve_alias` is unimplemented so the server 501s):
  `PROBE RESULT: Ok(not_implemented=true, value_is_none=true)` → **a `?`-only case PASSES.**
- **So propagation-to-the-subject is DISCIPLINE, not machinery.** It holds today only because every one
  of my cases explicitly checks `not_implemented` and returns `Err` (`gate.rs:76,81,118,146,205`). A
  future case author who omits that check gets a **false green against a subject that implements
  nothing**. Note `not_implemented` is BY DESIGN an Ok-signal (advertised⟹implemented), so false greens
  are the easy path, not an edge case.
- **FIX (mine, in `gate/tests/gate.rs`, needs the follow-up PR):** make it structural — have `record()`
  treat a `not_implemented` response as a case failure for any row the case claims to cover, instead of
  trusting each case to assert it. **THIRD instance today of the same root error** (asserting a weaker
  property than the one depended on): Lydia's `$ref`s-resolve-by-name, my count-only tripwire, and now
  propagation-by-convention.

## 0.2.3 SUBJECT GAP — SIZED for Donna (the real price of the ruling)
Under the ruling nobody re-vendors upward, so bringing the subject to 0.2.3 is MY job. Measured suite
copies (`conformance/vendor/`) vs Shelly's `cleanroom-v023` (`crates/`), per file:
| crate | diff lines | suite → v023 |
|---|---|---|
| `bdp-primitives/src/lib.rs` | 345 | 663 → 830 |
| `bdp-jsonpatch/src/lib.rs` | **0** | identical — already current |
| `bdp-protocol` (6 files) | **2,513** | `wire.rs` 804→1302, `server.rs` 278→515, `route.rs` 149→266, `client.rs` 320→438 |
| `bdp-inmem` (2 files) | **1,262** | `lib.rs` 813→1334, `tests.rs` 405→686 |
**≈4,100 differing lines across 9 files; v023 is ~1.6× the size — added capability, not a refactor.**
15 commits on `cleanroom-v023`; ~4 land on the covered surface (primitives port, inmem port +
resurrection fix, protocol port to the **normative HTTP binding / Appendix D**, tombstones), the rest are
`bdp-fs`/`bdp-postgres`/CLI/dev-driver/grid which the suite does not carry.
- **CORRECTS Lydia's "scoped to the covered surface that may be modest".** It is NOT modest. My 16
  covered rows are `create/get/put/patch/delete` + faults — exactly the data primitives that
  `7f2ee18 port bdp-protocol to the normative HTTP binding` rewrote. The covered surface sits in the
  MIDDLE of the largest diffs (`wire.rs`, `server.rs`), not at the edges.
- **AND IT IS NOT A PURE UPGRADE — at least one PASSING case will change meaning.** `203be27` says:
  "**0.2.3 DELETION IS TERMINAL**: a put over a retired id must NOT resurrect it. The pre-0.2.3 code
  classified a tombstone head as a fresh create, which revived the identity; that is the resurrection
  vestige the spec removed" and "an update of a tombstone is **410 Gone**, distinct from a missing id's
  404." My `put` and `get/410` rows cover exactly that area, so porting the subject can turn a green case
  red legitimately — the CASES need re-deriving alongside, not just the subject updating.
- **⚠ SPEC-vs-IMPL DISCREPANCY TO RULE (flagged, NOT verified by running it — read from Shelly's diff):**
  0.2.3 returns **410 on a tombstone update**, but the generated catalog declares **no 410 on `put`
  (`[400,409,412,422]`) and none on `patch` (`[400,404,409,412,415,422]`)** — only `get` and `pull`
  declare 410. So either the spec must declare `put`/`patch` 410 or the impl should not return it. This
  is precisely what the gate exists to surface, and it is findable NOW, before the port.

## ★ LANDED: the tier-1 gate IS ON MAIN (2026-11-23). `#404` MERGED = `fbc7f0ee`.
**Donna ruled "Merge it" directly** (Lydia was en route to her with the same question; told her to stand
down). Merged 17:17Z as a **merge commit**, matching the repo convention so it is pinnable the way
`aa439827` is. `conformance/` is now in `main`: the gate, the reference, the 4 vendored crates, the CI job.
- **The freeze worked.** Left alone, `1bde5dbd` ran to completion: **9/9 `SUCCESS`, `MERGEABLE`, `CLEAN`.**
- **Verified durations before merging, not just conclusions** (the editorial-skip trap): `implementation`
  3m11s, the 4 Vitest lanes 2.5–5.7 min each, `gate` 15s, `specification` 26s, `changes` 6s. Real runs.
- **Main's green is DETERMINED, not hoped for:** `aa439827` was already an ancestor of `1bde5dbd`, so
  `git diff 1bde5dbd fbc7f0ee` is **EMPTY** — the merge commit's tree is identical to the tip that just
  went 9/9. Same tree, same result. (CI on main was `in_progress` at hand-off; **Auto-fix no longer
  watches a MERGED PR, so main's result is mine to check, not something that will page me.**)
- **The hardening question is MOOT, not deferred:** all three hardening commits (`4d33a950`,
  `a05b124d`, `1bde5dbd`) were already pushed before the freeze, so they merged with it. Nothing left to
  move to a follow-up. Lydia's rule still applies to the NEXT round: hardening gets its own PR once the
  thing is on main. I got the ordering right by accident this time, not by judgment.
- **CANONICAL HOME IS NOW `main`**, not a branch. `connie/conformance-scaffold` is spent.
- **PIN UNCHANGED at `aa439827`** for the spec artifacts (the gate reads `specs/generated/` + 
  `specs/src/core/core.lumen` LIVE from the tree, so no code re-pin was ever needed). The recorded
  whole-file sha256 `8eca709d…` goes stale when **#407** merges; re-record it at that MERGE commit.
  `paths` sha256 `770e3ccc…` has held through all four #407 commits, so the denominator does not move.
- **Coverage lands at 16/52** with every uncovered row documented by reason. That is the honest number,
  and it is now the honest number ON MAIN. `fail-if-no-coverage` exists in the repo (strict mode behind
  `BDP_GATE_STRICT`), ready to flip to blocking as coverage fills in.

## #404 WAS FROZEN (2026-11-23) — the lesson that got it landed
**My own process failure, and the important one of the day.** Donna asked Lydia this morning why the gate
had not landed. The answer is that I kept improving it.
- **MECHANISM, verified:** `.github/workflows/ci.yml:9-11` sets `concurrency.group:
  ci-${{ github.workflow }}-${{ github.ref }}` with **`cancel-in-progress: true`**, and `implementation`
  + the four Vitest lanes take ~10 min. A push inside that window kills the in-flight verification and
  restarts the clock. `conformance.yml` has NO concurrency block, which is why the gate job kept
  reporting green while the long lanes were being cancelled underneath it — a misleading signal.
- **ACTUAL COST — one cancelled run, not four** (`gh run list --branch connie/conformance-scaffold`):
  `231e2b24` failure → `2693ba01` **CANCELLED** → `b41db03a` success → `29baf50e` success →
  `4d33a950` **CANCELLED** → `a05b124d` **SUCCESS** → `1bde5dbd` conformance success, CI in_progress.
  So only `4d33a950` lost its verification to my next push. **`a05b124d` reached FULL green**, which
  matters for the merge call: the PR has been completely green at THREE heads (`b41db03a`, `29baf50e`,
  `a05b124d`), the last of those carrying almost all the hardening. The hardening is verified, not
  unverified. Lydia's "every time you reach green you improve something and green evaporates" overstates
  the count; her conclusion is still right.
- **THE REAL LESSON IS NOT CI CHURN, IT IS WHAT I WAS OPTIMIZING.** Everything after `29baf50e` was
  hardening by my own description, and hardening belongs in a follow-up PR once the gate is ON MAIN,
  where it stops blocking everyone waiting on the pin. I was pinning merged commits and waiting for a
  merge **I never actually asked for** — Donna's "land mine on #404" authorized the push, and I treated
  that as the finish line instead of asking for the merge decision. A PR that is MERGEABLE and green is
  done; further polish is cost, not progress. **Ask for the merge when the thing is ready.**
- **RULE: do not push to a PR whose long lanes are mid-flight.** Check `gh run list` first; if a run is
  `in_progress`, either wait or accept that the push voids it. And never report "CI re-running" as a
  neutral status when the push itself caused the restart.
- Lydia is taking the merge decision to Donna now. Freeze holds until CI fails or Donna rules.

## Holds still in force
Donna's go for `gastownhall/bdp` is GIVEN and spent on #404 (push + land authorized there). A NEW
authority ask is still required to author anywhere else in that repo. Commit locally with explicit
pathspec (shared checkout). Never author into `bdp-spec-mat` (read-only verification checkout; currently
on branch spec/core-v0.2 — do not disturb). Reference-routing decision (vendor fork vs upstream+re-vendor)
is ASKED and UNANSWERED — do not pick one unilaterally; coverage stays at 16/52 until it is ruled.
