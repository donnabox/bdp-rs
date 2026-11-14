# BDP Conformance — Status Report

**From:** conformance workstream (session 69d6d7) · **Date:** 2026-11-13
**Spec pin:** `gastownhall/bdp` spec/nolinks @ `b555931c` (resource-model.md §7-8)
**Code:** `crates/bdp-conformance` on branch `cleanroom-conformance` (commits f348caf → a298fbb)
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

| subject | pass | fail | skip | reading |
|---|---:|---:|---:|---|
| **fs · direct** | 31 | 0 | 6 | clean; revision + versioned-only error cases relaxed (Unversioned) |
| fs · protocol | 21 | 6 | 10 | finding 1 (Unversioned lost → unpinned/NotFound-not-Erased) |
| fs · mixed | 21 | 6 | 10 | same as protocol |
| **terminus · direct** | 17 | 0 | 20 | clean; 20 skips = ops terminus doesn't advertise |
| terminus · protocol | 16 | 11 | 10 | finding 2 (create/patch/delete/apply it lacks → 501) |
| terminus · mixed | 16 | 11 | 10 | finding 2 + finding 3 (500 not 501 on the double hop) |
| **postgres · direct** | 31 | 0 | 6 | clean; 6 skips = Patch/Resolve/unversioned-only |
| postgres · protocol | 25 | 2 | 10 | finding 2 (×2: patch it lacks → 501) |
| postgres · mixed | 25 | 2 | 10 | finding 2 + finding 3 (500 on the double hop) |
| **TOTAL** | **203** | **38** | **92** | — |

**Every Direct (trait) column is clean and asserted.** All 38 failures are on the Protocol/Mixed
columns and trace to one root cause (§4). Zero harness errors anywhere (also asserted).

## 3. What the backends proved on the trait (independently verified)

- **postgres — ACID write-set rollback holds.** `apply-atomic-rollback`: a write-set
  `[Put{new}, Create{duplicate-id}]` fails on the duplicate create; pg's `BEGIN…ROLLBACK` discards
  the **whole** set — `new` never lands and the pre-existing resource is untouched (no stray
  revision). PASS. (Also passes on fs.)
- **postgres + terminus — revision/history + time-travel.** Both return pinned write refs, mint a new
  rev per write, and honour a **get pinned at an old rev** (reads the old state after an overwrite).
  terminus does it via native layer time-travel, pg via its append-only log. PASS on both.
- **capability-gating works as designed.** terminus advertises only Get/Put/Changes → 16 cases
  **Skip** (Create/Patch/Delete/Apply/Resolve/List), only its real surface is exercised, 0 false
  failures. fs advertises `Unversioned` → the 3 revision cases **relax out**. pg skips Patch/Resolve.
  The skip column is *designed behaviour*, not gaps.

## 4. Findings (Portia — protocol) · ONE root cause

**The wire does not proxy the backend's `capabilities()` to the client.** `RemoteScope::capabilities()`
returns a fixed set (get/create/put/patch/delete/apply) regardless of the backend it fronts. Every
Protocol/Mixed failure follows from this:

1. **`Unversioned` is lost over the wire.** fs advertises `Unversioned` (unpinned refs); `RemoteScope`
   doesn't, so fs-over-protocol *looks versioned* and the pinned-ref / revision cases run and fail
   ("versioned scope returned an UNPINNED write ref"). 4 fails each on fs·protocol/mixed.
2. **`RemoteScope` advertises ops the backing store lacks.** It advertises create/patch/delete/apply;
   terminus implements none of those four (9 fails) and pg implements no patch (2 fails) → the server
   answers `501 not-implemented` and the case fails. The subject claims a capability it can't honour.
3. **not-implemented error-mapping drifts under composition.** Single hop → `501 not-implemented`;
   Mixed (proto∘proto) → `500 backend`. The error→status mapping isn't idempotent across the boundary.

**Fix direction (Portia's call):** proxy the server's real `capabilities()` through `RemoteScope`
(resolves 1 & 2), and make the not-implemented status stable across hops (resolves 3). The conformance
tool intentionally gates the Protocol subject on what the *wire* presents, not the backend — so it
will keep flagging these until the wire proxies caps. **Do not treat them as harness bugs.**

## 5. How findings are classified (post-ruling)

Per Donna's Q1 ruling (§6), findings 1 & 2 are **HARD conformance FAILs** (promoted from advisory) and
routed to Portia. The acceptance gate now asserts: every **Direct** column is perfectly clean (no Fail,
no Errored) AND **no subject** produces an Errored outcome (a harness/transport defect, distinct from a
finding). The Protocol/Mixed failures (findings 1 & 2) are real non-conformances under a **tracked
waiver** until Portia proxies capabilities() over the wire — surfaced as FAILs in the grid, allowed to
fail the wire columns only, and the waiver tightens to "all columns clean" once the fix lands. Finding 3
(501→500 status drift) stays reported.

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
- **For Portia:** findings 1-3 (§4) — the caps-proxying gap (now HARD fails per Q1) and the
  limits-exceeded code.
- Local only. Nothing pushed, nothing outward, pending Donna's word via Shelly.
