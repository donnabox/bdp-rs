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

## 2. The grid (23 cases × 9 subjects)

14 core + 6 query + 3 revision cases, plus a per-subject "advertised ⟹ implemented" check pass.

| subject | pass | fail | skip | reading |
|---|---:|---:|---:|---|
| **fs · direct** | 30 | 0 | 3 | clean; 3 revision cases relaxed (Unversioned) |
| fs · protocol | 18 | 4 | 8 | findings 1 (×4: put-get + 3 revision, Unversioned lost) |
| fs · mixed | 18 | 4 | 8 | same as protocol |
| **terminus · direct** | 11 | 0 | 16 | clean; 16 skips = ops terminus doesn't advertise |
| terminus · protocol | 13 | 9 | 8 | finding 2 (create/patch/delete/apply it lacks → 501) |
| terminus · mixed | 13 | 9 | 8 | finding 2 + finding 3 (500 not 501 on the double hop) |
| **postgres · direct** | 26 | 0 | 5 | clean; 5 skips = Patch/Resolve not advertised |
| postgres · protocol | 20 | 2 | 8 | finding 2 (×2: patch it lacks → 501) |
| postgres · mixed | 20 | 2 | 8 | finding 2 + finding 3 (500 on the double hop) |
| **TOTAL** | **169** | **30** | **72** | — |

**Every Direct (trait) column is clean and asserted.** All 30 failures are on the Protocol/Mixed
columns and trace to one root cause (§4). Zero harness errors.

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

## 5. How findings are classified (per lane-lead ruling)

Pending the spec ruling in §6, findings 1–3 are **reported, not promoted to a hard failure and not
dropped**. The acceptance gate asserts only the **Direct** columns are clean; the Protocol/Mixed
failures are surfaced for Portia but do not fail CI. Whichever way §6 resolves, surfacing them is
correct.

## 6. What the two open spec questions gate (Lydia / Donna)

Both define "conforms" at the **capability boundary**. Until ruled, the harness reports findings 1-2
rather than hard-failing them.

- **Q1 — Is `advertised ⟹ implemented` a conformance REQUIREMENT?** i.e. must a scope that lists a
  capability in `capabilities()` honour it? If **yes**, findings 1-2 become hard FAILs (the protocol
  subject genuinely violates the contract by advertising ops it can't do). If **advisory**, they stay
  reported findings. The harness already has the check; the ruling only sets its severity.
- **Q2 — Must a non-advertised primitive answer `not_implemented` specifically?** Or may a scope
  reject differently (a plain error)? This decides whether the negative check ("unadvertised ⟹
  not_implemented") is a FAIL or advisory, and it also bears on finding 3 (what a not-implemented op
  should return over the wire).

Error-shape cases (RevisionMismatch on `if_rev`, Conflict shapes, Erased-vs-NotFound discipline) are
**held** until these land, so they're built on decided ground rather than guesses.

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

- **Done:** harness + transport matrix; core (14), query (6), revision (3) case families; the two
  capability checks; 9-subject local runner. Every Direct column green.
- **Held (waiting on others):** error-shape cases (Q1/Q2 above), eval (Rachel's typed LumenAst),
  export/import.
- **For Portia:** findings 1-3 (§4) — the caps-proxying gap.
- Local only. Nothing pushed, nothing outward, pending Donna's word via Shelly.
