# BDP Conformance — Status Report

> ## ⚠ THE GRID IN §2 IS STALE. It is the pre-v023 reading.
>
> **It reports 28 cases × 13 subjects, totalling 351 / 0 / 143 — that is the MERGE-BASE suite**, and
> it includes six per-subject rows for `terminus` and `dolt`, two backends that **do not compile**
> (31 and 9 errors). Those two are why the live matrix is a buildable 3 × 3 rather than 13 subjects.
> Dated 2026-11-13 and pinned to no code sha, so it stayed unfalsifiable while the suite moved three
> times underneath it.
>
> **The live reading, and re-derive it rather than trusting this line:**
>
> ```
> cargo test -p bdp-conformance --features full-grid -- --nocapture   # 9 subjects: 3 backends × 3 transports
> cargo test -p bdp-conformance -- --nocapture                        # 2 subjects: Direct only, no wire, no fs
> ```
>
> **NO FIGURES ARE QUOTED HERE ANY MORE, deliberately.** The previous version of this paragraph
> carried four of them, pinned to `c41d0cc`, and all four were stale within three shas — which is
> precisely the failure the paragraph below this one predicts. Re-measuring by hand restarts the
> clock; removing the figures stops it. Run a command above and read its own `TOTAL:` and
> `COMPOSITION:` lines.
>
> **BOTH commands, because the feature set is a coordinate and one of them was missing for a week.**
> `full-grid` gates the wire transport and fs, so the default build is a dependency-light Direct-only
> run over two backends. Every figure this suite's author quoted for days came from the `full-grid`
> form alone; the default build went unexercised until a peer's fix (`5d856b2`) landed in a test file
> that only the default build compiles differently. A number from one tells you nothing about the
> other.
>
> **Two vacuity probes report mostly-`fail` rows, and those "failures" are the probes working**: a
> subject that advertises everything and implements nothing must fail, and both enclosing tests pass.
>
> **Quote a figure from here with its tree, sha, package filter, feature set AND subject count.**
> `cargo test --workspace` is not among the commands above because it **does not build** —
> `bdp-dolt` and `bdp-terminus` are workspace members speaking a primitives vocabulary retired many
> commits ago. So no figure in this repo is ever a whole-workspace figure, and a crate-scoped total
> read as one is the same error as reading a 9-subject total as a 13-subject one: different
> denominators, not better and worse coverage.
>
> **THREE families are off the core board, now for ONE shared reason but by two different
> mechanisms — and a FOURTH is on the board, core, and still unmeasurable.** That split used to read
> "four families, three reasons": `resolve`'s ruling collapsed three reasons into one, and
> `revisions`/`push` landing moved two names out of the last row entirely. The reasons live in the
> probe arms in `src/runner.rs`, which is the version that cannot go stale apart from the code:
>
> | family | why it is off | how it skips |
> |---|---|---|
> | `apply` | the deferred `batch` pack; resurfaces in stdlib | `not advertised` — the probe runs |
> | `evaluate` | the deferred `eval = query` pack | `no method` — `Subject` does not mirror it |
> | `resolve` | the deferred stdlib **batch get**. **RULED** (Donna, confirmed by Lydia, 2026-11-24): it becomes an operation in stdlib, so it joins the two above rather than being held for a missing reason | `not advertised` — the probe runs |
> | `cancel` | a core **PRIMITIVE** whose capability record is **PACKAGED** beside `call`'s, so core carries no advertisement for it to read — unmeasurable BY DESIGN, not by omission | it does not skip; it is not counted at all |
>
> That last row is the one no total can hold. `cancel` is **not covered, not skipped and not
> counted** — invisible, which is indistinguishable from absent in every figure above.
>
> **`revisions` and `push` WERE in that row and are now out of it.** Both gained
> `PrimitiveCapabilities` variants, both sit in `CoreCapabilities`' eleven, and both are now probed
> and counted like the other nine — `CapKind::ALL` is **16** families, not 14. The three statuses
> that row used to conflate are set out on `CapKind::ALL` in `src/caps.rs`: core-with-a-core-record
> (the eleven), core-with-a-packaged-record (`call`, `cancel`), and not-a-primitive-at-all (`apply`,
> `resolve`, `evaluate`, absent from §3.3's index). **A ruling that excludes the third does not reach
> the second** — "not in `CoreCapabilities`" is not "not core", and the two come apart for exactly
> `call` and `cancel`. Conflating them cost two sessions an hour. See that doc comment for the
> mechanism and the required order for closing `cancel`.
>
> **This banner is a stopgap, not a fix.** A hand-maintained numbers document rots by construction,
> and re-measuring it by hand would only restart the clock — which is what the date above already
> did. The settled intent (Lydia, 2026-11-24) is to **generate this report from the suite**, or retire
> it as a numbers doc and keep it for the prose. Until then, §2 is history and the commands above are
> the truth.
>
> **The figure removal above is the SMALL half of that intent, taken because it needed no ruling:**
> a paragraph that quotes no numbers cannot carry stale ones. Which of generate-vs-retire §2 itself
> gets is Lydia's call, not taken here.

**From:** conformance workstream (session 69d6d7) · **Date:** 2026-11-13
**Spec pin:** `gastownhall/bdp` spec/nolinks @ `b555931c` (resource-model.md §7-8)
**Code:** `crates/bdp-conformance` on branch `cleanroom-conformance` (merged `cleanroom-inmem` efca678 — all fixes + AlreadyExists + LimitExceeded emit-wave + inmem backend in)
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

## 2. The grid (28 cases × 13 subjects — 4 backends × Direct/Protocol/Mixed + inmem Direct)

14 core + 6 query + 3 revision + 5 error-shape cases, plus a per-subject capability-check pass
(advertised ⟹ implemented AND unadvertised ⟹ not_implemented — Donna's Q1/Q2, §6).

FINAL grid — all fixes integrated + the 409 existence-conflict code (`AlreadyExists`, Lydia §71-72)
and the over-limit code (`LimitExceeded{capability:"list"}`) wired across pg/fs/dolt, with the
transitional `Unprocessable` stand-in retired; plus **inmem** (in-memory Ephemeral substrate) as a
Direct-only 5th backend. **FULLY CLEAN, ZERO WAIVERS, ZERO TRANSITIONAL ARMS.**

| subject | pass | fail | skip | reading |
|---|---:|---:|---:|---|
| **fs · direct** | 33 | 0 | 5 | clean; revision + versioned-only cases relaxed (Unversioned) |
| fs · protocol | 24 | 0 | 14 | clean |
| fs · mixed | 24 | 0 | 14 | clean |
| **inmem · direct** | 37 | 0 | 1 | clean — versioned Ephemeral; mirrors pg/dolt Direct (full non-graph surface) |
| **terminus · direct** | 17 | 0 | 21 | clean; skips = ops terminus doesn't advertise (incl. create-already-exists) |
| terminus · protocol | 15 | 0 | 23 | clean (unsupported ops now read as not_implemented over the wire) |
| terminus · mixed | 15 | 0 | 23 | clean |
| **postgres · direct** | 37 | 0 | 1 | clean |
| postgres · protocol | 28 | 0 | 10 | clean |
| postgres · mixed | 28 | 0 | 10 | clean |
| **dolt · direct** | 37 | 0 | 1 | clean — mirrors postgres exactly (versioned SQL + graph) |
| dolt · protocol | 28 | 0 | 10 | clean |
| dolt · mixed | 28 | 0 | 10 | clean |
| **TOTAL** | **351** | **0** | **143** | — |

**Every column is clean — five backends, trait and wire, homogeneous and mixed.** Zero failures,
zero harness errors, zero waivers (asserted). The Skips are capability-gating working as designed (a
scope is tested only on what it advertises). dolt mirrors postgres cell-for-cell (both versioned SQL
with a graph surface); inmem mirrors them on Direct (versioned, full surface MINUS graph — it advertises
`Apply{acyclicity:false}` and no walk, so the future Conflict/edges family will skip it by advertisement).
inmem is **Direct only** — no protocol server is wired for it yet (Portia follow-on), so it has no
Protocol/Mixed column.

**The conformance loop closed end to end:** the harness found findings 1-5 → Donna ruled on the
capability-boundary semantics → Portia and the backend authors fixed them → this suite re-ran and
verifies the grid clean, with no waiver left standing.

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

## 4. Findings — all CLOSED (the loop, run five times)

Each finding followed the same arc: the harness surfaced it, Donna ruled where semantics were at stake,
the owning author fixed it, and a re-run verified. All five are now closed; the grid is clean.

1. **Unversioned lost over the wire** (protocol — Portia). `RemoteScope` advertised a fixed cap set, so
   fs-over-protocol looked versioned and returned unpinned refs. **Fixed** (186f843): a
   `GET /{scope}:capabilities` discovery endpoint; `RemoteScope::connect` proxies the backend's real caps.
2. **`RemoteScope` over-advertised ops the backend lacks** (protocol — Portia). Same root cause; **fixed**
   by the same caps-proxying change — terminus/pg over-protocol no longer claim ops they can't do.
3. **not-implemented status drift under composition** (protocol — Portia). `501` single hop vs `500`
   double hop; folded into finding 4 (the status-mapping issue) and **fixed** with it.
4. **Unsupported op over the wire returned a `Backend` error, not `not_implemented`** (protocol — Portia).
   Surfaced *by* the fix for 1 & 2: with caps proxied honestly, the Q2 negative check ran for real over
   the wire and caught that `RemoteScope` decoded a `501` as an error. Per Donna's Q2 a `RemoteScope`
   (which IS a `BdpScope`) must answer `not_implemented` for an unsupported op. **Fixed** (6f2d7b2): the
   client now decodes `501 → Ok(not_implemented)`, mirroring the trait default. terminus·protocol/mixed
   went 11/4 → 15/0.
5. **dolt's `delete` was not idempotent** (backend — dolt). Surfaced the moment dolt was added as a
   subject (at d302658): a second delete of an already-gone resource errored `nothing to commit` instead
   of a no-op success (the BDP trait requires idempotent delete; fs/pg honour it). **Fixed** in the dolt
   graph increment (90209ee) — dolt·direct went 35/1 → 36/0 and now mirrors postgres cell-for-cell.

## 5. Acceptance — ZERO WAIVERS

With all five findings closed, the acceptance gate asserts the end state: **every column — all four
backends × {Direct, Protocol, Mixed} — is perfectly clean, no Fail and no Errored, anywhere.** No
tracked exceptions remain. A capability-gated Skip is expected and reported (a scope is tested only on
what it advertises); only Fail/Errored count against the gate. Any regression — a backend breaking a
primitive, or a transport diverging from the trait — turns the suite red.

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
- **Refinement (Donna) — a DISTINGUISHED "limits exceeded" code, now FULLY INTEGRATED, no stand-in.**
  ABSENT (op unsupported) → `not_implemented`; LIMITS-EXCEEDED (op advertised, request over its limits)
  → its OWN code, *not* `not_implemented`. Shipped as `BdpError::LimitExceeded { capability, limit,
  detail }` (wire 422). `errors/list-over-limit-condition` asserts the variant + `capability == "list"`
  SPECIFICALLY — the transitional `Unprocessable` stand-in is retired. The probe is **per-backend**,
  because each backend's over-limit boundary is where ITS advertised list caps end: pg + dolt advertise a
  SUBSET of condition kinds → probed with an unadvertised kind (`Contains`, `limit:"conditions"`); fs
  advertises all eight kinds → probed with a Regex `Matches` (fs does Substring+Glob, not Regex,
  `limit:"matches"`). All three emit up-front/data-independent. The `limit` string is backend-specific
  and provisional (finalized by the caps/Types co-design), so the suite asserts the variant + capability,
  not the string. Over the wire, `list` isn't advertised by `RemoteScope`, so the over-limit assertion
  runs on the Direct column of each backend (see §8 observation).

Error-shape cases are now built on this decided ground: `errors/create-already-exists`
(`AlreadyExists`, 409 — see below), `errors/delete-if-rev-mismatch` (RevisionMismatch on a bad
`if_rev`), `errors/erased-on-versioned-delete` (tombstone = Erased on a versioned scope),
`errors/notfound-on-unversioned-delete` (NotFound on fs), and the limits seam above. Declared-constraint
Conflict shapes (uniqueness/cycle, which need the edges/graph surface) remain for a later family.

- **The 409 existence-conflict code — `AlreadyExists`, now INTEGRATED (Lydia §71-72).** `create` of an
  already-existing id is an EXISTENCE conflict carrying its OWN code — `BdpError::AlreadyExists` (wire
  409 `already-exists`) — kept DISTINCT from a declared `constraint-violation` (`Conflict`) and from
  `RevisionMismatch`. All three write-capable backends (pg/fs/dolt) emit it. `errors/create-already-exists`
  asserts the specific code (create a client id, create the SAME id again → `AlreadyExists`) across
  Direct/Protocol/Mixed; terminus self-gates out (no `create`). `core/create-duplicate-rejected` stays
  the looser sibling (any principled rejection). This closes the 409 taxonomy:
  constraint-violation / revision-mismatch / already-exists.

## 7. For an outside BDP-service author

- **What "conformant" looks like here:** pick the primitives you support, advertise them truthfully in
  `capabilities()`, and the only universal floor is `get`. Everything the tool runs against you is
  gated on what you advertise — you are never failed for an op you don't claim. If you DO advertise it
  you must honour it in-limits (Donna's Q1), and an op you DON'T support must answer `not_implemented`
  (Q2); a missing resource is `NotFound`; if you're versioned, pinned-rev `get` must time-travel; if you
  support `apply`, a failing write-set must roll back whole.
- **How to point the tool at your service:** your endpoint fronted by a `RemoteScope` (or your own
  `BdpScope` client) is just another *subject* — add it as a column and the same 28 cases run against
  it over the wire. The five reference backends show the range: fs (near-full, Unversioned/git),
  terminus (minimal Get/Put/Changes, versioned), postgres + dolt (full versioned SQL with a graph), and
  inmem (versioned Ephemeral, full surface minus graph — Direct only until a protocol server is wired).

## 8. Status & next

- **Done:** harness + transport matrix; core (14), query (6), revision (3), error-shape (5) case
  families; the capability checks both ways (Q1 advertised⟹implemented + Q2 unadvertised⟹not_implemented);
  the 409 existence-conflict code (`AlreadyExists`) and the over-limit code (`LimitExceeded`, per-backend
  probe) across pg/fs/dolt — **no transitional arms left**; 13-subject local runner (5 backends: pg/fs/dolt
  × Direct/Protocol/Mixed, terminus likewise, inmem Direct-only). **All findings 1-5 closed; the grid is
  fully clean (351/0/143), zero waivers, zero transitional arms, and the acceptance asserts it. The
  capability-boundary story — absent / over-limit / the 409 family — is now closed across the whole grid.**
- **Observation (not a finding, pre-existing):** `RemoteScope` does not advertise `list` over the wire, so
  every `list`/`query` case (incl. `list-over-limit-condition`) runs only on each backend's Direct column
  and Skips on Protocol/Mixed. Wire coverage of `list` would need the caps-proxy to carry `ListCaps`; a
  natural slice once the caps/Types co-design settles the condition/mode vocabulary.
- **Held (waiting on others):** eval (Rachel's typed LumenAst), export/import, a Conflict/edges family (now
  that pg + dolt both advertise acyclicity, uniqueness/cycle cases are a natural next slice).
- Local only. Nothing pushed, nothing outward, pending Donna's word via Shelly.
