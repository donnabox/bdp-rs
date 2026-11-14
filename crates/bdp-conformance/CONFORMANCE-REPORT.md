# BDP Conformance — Status Report

**From:** conformance workstream (session 69d6d7) · **Date:** 2026-11-13
**Spec pin:** `gastownhall/bdp` spec/nolinks @ `b555931c` (resource-model.md §7-8)
**Code:** `crates/bdp-conformance` on branch `cleanroom-conformance` (merged `cleanroom` 186f843 — Portia's caps fix)
**Scope:** local only — nothing pushed, nothing outward. Companion: `DESIGN.md` (same directory).
**Run it:** `cargo test -p bdp-conformance --test conformance -- --nocapture`

Three readers in mind: **Portia** (the findings — all yours to fix, §4/§5), **Lydia** (what the two
open spec questions gate, §6), and **an outside BDP-service author** (the grid + what "conformant"
looks like, §2/§7).

---

## 1. What this is

One framework that is both the **suite** (shared cases + harness) and the **tool** (point it at a
scope, it runs the checks and reports). A case is authored **once** against the `BdpScope` trait and
driven through every transport, so the trait and the wire are checked to agree.

**Design in brief** (full rationale in the design note):
- **`BdpScope` IS the conformance surface.** A *subject under test* is a `BdpScope`; a *transport* is
  a `BdpScope → BdpScope` decorator: **Direct** (the backend itself), **Protocol**
  (`RemoteScope( Server::new(backend) )` over real HTTP), **Mixed** (protocol-over-protocol). The same
  case runs on each because `RemoteScope` is itself a `BdpScope`.
- **`Subject`** — an object-safe mirror of `BdpScope` (async-fn-in-trait isn't dyn-safe), so the
  matrix is runtime data. Futures are non-`Send`; everything is driven on a single task (no spawn).
- **Capability-gating** — read `capabilities()`; a case runs only if the subject advertises what it
  needs, else it is **Skipped** (reported, never a failure). `Unversioned` relaxes revision
  expectations scope-wide.
- **`not_implemented` vs a real failure** — the three-way `Ok(value)` / `Ok(not_implemented)` /
  `Err(BdpError)`. **Skip** is decided *before* a case runs, by capabilities; a `not_implemented` seen
  *during* an advertised op is a **Fail** (the advertised ⟹ implemented rule); a `BdpError` is a
  semantic outcome a case asserts on.

## 2. The grid (27 cases × 9 subjects)

14 core + 6 query + 3 revision + 4 error-shape cases, plus a per-subject capability-check pass
(advertised ⟹ implemented AND unadvertised ⟹ not_implemented — Donna's Q1/Q2, §6).

Grid AFTER Portia's capability-proxying fix (merged `cleanroom` 186f843 → `cleanroom-conformance`):

| subject | pass | fail | skip | reading |
|---|---:|---:|---:|---|
| **fs · direct** | 31 | 0 | 6 | clean; revision + versioned-only error cases relaxed (Unversioned) |
| fs · protocol | 23 | 0 | 14 | **clean** — Unversioned now carried over the wire (finding 1 closed) |
| fs · mixed | 23 | 0 | 14 | **clean** |
| **terminus · direct** | 17 | 0 | 20 | clean; 20 skips = ops terminus doesn't advertise |
| terminus · protocol | 11 | 4 | 22 | **finding 4** (Q2: unsupported op over wire → 501, not not_implemented) |
| terminus · mixed | 11 | 4 | 22 | finding 4 (500 on the double hop) |
| **postgres · direct** | 36 | 0 | 1 | clean; backend now advertises Patch/Resolve (merged) |
| postgres · protocol | 27 | 0 | 10 | **clean** — caps proxied, no over-advertising (finding 2 closed) |
| postgres · mixed | 27 | 0 | 10 | **clean** |
| **TOTAL** | **206** | **8** | **119** | — |

**Findings 1 & 2 are CLOSED and verified** — fs and postgres wire columns are now clean. Every Direct
column is clean. The 8 remaining failures are all the **new finding 4** (terminus wire only). Zero
harness errors anywhere (asserted). The loop closed: *harness found 1 & 2 → Donna ruled → Portia fixed
→ conformance re-run confirms, and surfaces the next one.*

## 3. What the backends proved on the trait (independently verified)

- **postgres — ACID write-set rollback holds.** `apply-atomic-rollback`: a write-set
  `[Put{new}, Create{duplicate-id}]` fails on the duplicate create; pg's `BEGIN…ROLLBACK` discards
  the **whole** set — `new` never lands and the pre-existing resource is untouched (no stray
  revision). PASS. (Also passes on fs.)
- **postgres + terminus — revision/history + time-travel.** Both return pinned write refs, mint a new
  rev per write, and honour a **get pinned at an old rev** (reads the old state after an overwrite).
  terminus does it via native layer time-travel, pg via its append-only log. PASS on both.
- **capability-gating works as designed.** terminus advertises only Get/Put/Changes → 20 cases
  **Skip** (Create/Patch/Delete/Apply/Resolve/List + their error-shapes), only its real surface is
  exercised, 0 false failures. fs advertises `Unversioned` → the revision + versioned-only error cases
  **relax out**. (Post-merge, pg now advertises Patch/Resolve, so it skips almost nothing.) The skip
  column is *designed behaviour*, not gaps.

## 4. Findings (Portia — protocol)

**Findings 1 & 2 — CLOSED (verified by re-run).** Root cause was: the wire did not proxy the backend's
`capabilities()` to the client (`RemoteScope` advertised a fixed set regardless of backend). Portia's fix
(`cleanroom` 186f843) added a `GET /{scope}:capabilities` discovery endpoint; `RemoteScope::connect`
fetches it once and advertises the backend's real caps (intersected with what it forwards). Re-running
the suite confirms: fs·protocol/mixed and postgres·protocol/mixed are now **clean**. `Unversioned` rides
the wire (fs correctly looks unversioned → revision cases skip); `RemoteScope` no longer over-advertises.
*Finding 3 (501→500 status drift) folds into finding 4 — the underlying issue is the status mapping, now
exercised honestly.*

**Finding 4 — NEW, surfaced by the fix (Portia — protocol).** With caps now proxied correctly, the Q2
negative check (an unsupported op must answer `not_implemented`) is exercised honestly over the wire and
catches a gap: for an op a scope genuinely doesn't support, the server returns HTTP `501 not-implemented`
and `RemoteScope` decodes that as a `Backend` **error**, NOT as the `not_implemented` signal. Per Donna's
Q2 a `RemoteScope` (which IS a `BdpScope`) must answer `not_implemented` for an unsupported op, not an
error. 8 fails: terminus·protocol/mixed × {create, patch, delete, apply} (terminus genuinely lacks those;
fs/pg advertise enough that the negative check doesn't probe a 501 path).

**Fix direction (Portia's call):** map a `501`/`not-implemented` response back to `Ok(not_implemented)` in
the client (or short-circuit: `RemoteScope` returns `not_implemented` for an op not in its proxied caps,
mirroring the trait default). The double-hop `500` is the same gap one layer out. **Not a harness bug** —
the tool gates on what the wire presents, which is now the backend's real caps.

## 5. How findings are classified (current)

Findings 1 & 2 are **closed**; the acceptance gate tightened accordingly. It now asserts: every **Direct**
column is perfectly clean, **no subject** produces an Errored outcome, AND every remaining failure is the
tracked **finding 4** (a terminus-wire Q2 negative check returning `501` instead of `not_implemented`).
Any other failure — a Direct failure, or any wire failure that isn't finding 4 — turns the suite red. So
fs and postgres wire columns are now held strictly clean; only finding 4 is waived, pending Portia. When
Portia maps `501 → not_implemented`, the waiver drops and the whole grid is clean.

## 6. The two spec questions — RULED (Donna, 2026-11-13)

Both defined "conforms" at the **capability boundary**. Both are now settled; the harness encodes them.

- **Q1 — advertised ⟹ implemented: YES, a REQUIREMENT.** A scope that lists a capability must honour
  it. **Nuance:** `not_implemented` is legal *only* when the request EXCEEDS the op's advertised limits
  (e.g. a batch past `max_batch`, a List condition not advertised). So an advertised op given an
  **in-limits** request that returns `not_implemented` = **hard FAIL** → findings 1 & 2 are now hard
  fails. The harness's capability probes are in-limits, so they correctly fail on `not_implemented`.
- **Q2 — unsupported ⟹ not_implemented: YES, specifically.** An unsupported primitive MUST answer
  `not_implemented`, not some other rejection. The harness now runs a **negative check** per subject
  (every unadvertised primitive is probed and must answer `not_implemented`) — all three backends pass
  it (e.g. terminus's create/patch/delete/apply/resolve/list all answer `not_implemented`).
- **Refinement (Donna) — a DISTINGUISHED "limits exceeded" code.** ABSENT (op unsupported) →
  `not_implemented`; LIMITS-EXCEEDED (op advertised, request over its limits) → its OWN code, *not*
  `not_implemented`. That code is still being designed (Portia + Lydia). The harness keeps a **seam**
  for it: `cases/errors.rs::is_limits_exceeded` — over-limit refusals are modelled as a DISTINCT outcome
  from absent, today accepting the `Unprocessable` stand-in, with one `TODO` line where the real code
  slots in. `errors/list-over-limit-condition` exercises it (postgres: a `Contains` filter it doesn't
  advertise → the limits-exceeded path, asserted NOT to degrade to `not_implemented`).

Error-shape cases are now built on this decided ground: `errors/delete-if-rev-mismatch` (RevisionMismatch
on a bad `if_rev`), `errors/erased-on-versioned-delete` (tombstone = Erased on a versioned scope),
`errors/notfound-on-unversioned-delete` (NotFound on fs), and the limits seam above. Conflict shapes
(uniqueness/cycle, which need the edges/graph surface) remain for a later family.

## 7. For an outside BDP-service author

- **What "conformant" looks like here:** pick the primitives you support, advertise them truthfully in
  `capabilities()`, and the only universal floor is `get`. Everything the tool runs against you is
  gated on what you advertise — you are never failed for an op you don't claim. If you advertise it,
  you must honour it (pending Q1) and a missing resource must be `NotFound`; if you're versioned,
  pinned-rev `get` must time-travel; if you support `apply`, a failing write-set must roll back whole.
- **How to point the tool at your service:** your endpoint fronted by a `RemoteScope` (or your own
  `BdpScope` client) is just another *subject* — add it as a column and the same 23 cases run against
  it over the wire. The three reference backends (fs/terminus/postgres) show the range: a near-full
  scope, a minimal Get/Put/Changes scope, and a versioned SQL scope.

## 8. Status & next

- **Done:** harness + transport matrix; core (14), query (6), revision (3), error-shape (4) case
  families; the capability checks both ways (Q1 advertised⟹implemented + Q2 unadvertised⟹not_implemented);
  the limits-exceeded seam; 9-subject local runner. Every Direct column green and asserted.
- **Held (waiting on others):** the dedicated limits-exceeded code (Portia + Lydia — seam is ready),
  eval (Rachel's typed LumenAst), export/import, Conflict/edges family.
- **For Portia:** findings 1 & 2 are **closed** (caps-proxying fix verified); **finding 4** (§4) is open —
  map a `501`/not-implemented wire response back to the `not_implemented` signal. Plus the limits-exceeded
  code (seam ready).
- Local only. Nothing pushed, nothing outward, pending Donna's word via Shelly.
