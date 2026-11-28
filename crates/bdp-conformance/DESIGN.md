# BDP Conformance — Framework Design Note

**Author:** conformance workstream (session 69d6d7) · **For review:** Shelly (lane lead) → Lydia for spec questions
**Date:** 2026-11-13 · **Spec pin:** `gastownhall/bdp` spec/nolinks @ `b555931c` (resource-model.md §7–8)
**Crate:** `crates/bdp-conformance` (new) · **Status:** DESIGN — not built broadly yet, awaiting your read.

> **The pin line above is a DATED RECORD, not a current claim** — it is scoped by the `Date:` beside it and stays as written. For the spec state this code actually implements, provenance is per-site (a sha, a PR and a normative line); `../bdp-protocol/PIN.md` carries the pin history and the open question of whether these crates pin at all. For live grid figures run the full-grid command rather than reading a number here.


---

## 0. What this is

One framework that is both the **conformance suite** (shared cases + harness) and the
**conformance tool** (point it at a scope, it runs the checks and reports). A case is authored
**once** and driven through **any transport** — the in-process Rust trait, the wire protocol, and
mixed stacks that cross the boundary — proving the trait and the protocol agree.

It keys off the **sealed nominal model** (`resource-model.md` §1–16 + the `BdpScope` trait). The
kind-model material (§17–62′) is the *future* Lumen-lift revision and explicitly "does NOT touch
blessed b555931c" — conformance ignores it.

## 1. The one idea: `BdpScope` is the conformance surface, a transport is a decorator

Everything rests on a fact already true in the code: **`RemoteScope` IS a `BdpScope`**, and
`Server<S: BdpScope>` wraps *any* `BdpScope` and serves it over HTTP. So the trait is the single
interface every subject presents, whether it is a local backend or a remote client.

- A **subject under test** is a `BdpScope`.
- A **transport** is a function `BdpScope → BdpScope` (a decorator):
  - **Direct** = identity (the backend itself) → *homogeneous trait*.
  - **Protocol** = `backend ↦ RemoteScope( Server::new(backend) )` → *homogeneous protocol*.
  - **Mixed** = any composition that crosses the boundary more than once, e.g.
    `Protocol ∘ Protocol` (wire-over-wire), by nesting decorators.
- A **case** is written against a `BdpScope` and never names a transport. The **harness** runs each
  case under each `(backend × transport)` cell of the matrix. Agreement across the row = trait ≡
  protocol.

Because a transport both **consumes and produces** a `BdpScope`, transports **compose** — that is
exactly what makes "author once, run everywhere, including mixed" fall out instead of being special-cased.

## 2. Two shims close the loop (the only non-obvious engineering)

`BdpScope` uses `async fn` in a trait → it is **not dyn-safe**, and `Server` needs a concrete
`S: BdpScope`. To get a *runtime* matrix (a `Vec` of heterogeneous subjects) AND keep transports
composable, the crate adds two small adapters — nothing semantic, pure plumbing:

1. **`Subject`** — an object-safe mirror of `BdpScope` with boxed futures
   (`fn get(..) -> BoxFuture<..>`, one per primitive) and a blanket `impl<S: BdpScope> Subject for S`.
   Cases hold `&dyn Subject`; the harness holds `Arc<dyn Subject>`. This is what makes the matrix runtime data.
2. **`DynScope(Arc<dyn Subject>)`** — the inverse: `impl BdpScope for DynScope`, forwarding to the
   inner `dyn Subject`. This lets a `dyn Subject` be **re-wrapped** by `Server` / the Protocol
   transport. So a transport is `Arc<dyn Subject> → Arc<dyn Subject>` and compositions nest freely.

Round trip: `BdpScope → (blanket) → dyn Subject → (DynScope) → BdpScope`. Backends and `RemoteScope`
plug in with zero changes. If the team would rather not carry two shims, the fallback is a macro that
monomorphizes each case per transport — uglier reporting, no runtime matrix. I recommend the shims.

## 3. How a case is expressed

```rust
pub struct Case {
    pub id: &'static str,              // "core/create-get-roundtrip"
    pub requires: Requirements,        // capability gate (§4)
    pub run: for<'a> fn(&'a dyn Subject, &'a Ctx) -> BoxFuture<'a, Outcome>,
}
```

- `requires` lists the capabilities the case needs (e.g. `Create + Get`). Declared, not discovered.
- `run` drives the subject and returns an `Outcome` (§5). A `Ctx` carries a fresh id allocator /
  scratch namespace so cases don't collide and can run against a shared live store.
- Cases live in `src/cases/` grouped by concern (`core`, `revision`, `changefeed`, `apply`, `errors`…),
  each exporting a `fn cases() -> Vec<Case>`. The suite is the union.

Authoring rule: a case asserts on **observable BDP semantics only** (what `get`/`resolve`/`changes`
report), never on a backend's internals — that is what keeps it transport-portable.

## 4. Capability-gating (a scope is tested only on what it advertises)

The gate reads `subject.capabilities()` and reduces it to a `CapSet` (presence of each
`PrimitiveCapabilities` variant + the sub-flags that matter: `if_match`, `server_allocates_id`,
`Unversioned`, …). Before a case runs:

- `requires ⊆ advertised` → run it.
- otherwise → **Skip(unsupported)** — reported as skipped, **never** a failure.

Two capability-level conformance checks the harness runs per subject, independent of the cases:

- **Advertised ⟹ implemented.** For each advertised primitive, a benign probe must NOT come back
  `not_implemented` — if it does, that's a **Fail** (the scope lied in `capabilities()`).
- **Not-advertised ⟹ not_implemented** (negative check, opt-in). An unadvertised primitive should
  answer `not_implemented`, not partially work.

The **`Unversioned`** cap is special — it is a *scope-wide relaxation*, not a primitive. When present
(e.g. the git-backed fs store), the gate flips revision-dependent expectations for the whole subject:
write refs are `rev: None`, pinned-rev (time-travel) `get` is not honored, and the changefeed is not
revision-bearing. Revision cases carry `requires: versioned` and are skipped for such a scope.

## 5. `not_implemented` vs a real failure (the three-way outcome)

Every primitive returns `Result<BdpResult<T>, BdpError>`. That gives a clean three-way the harness
leans on:

| signal | meaning | case verdict |
|---|---|---|
| `Ok(BdpResult{ value: Some(..) })` | success | evaluate the value |
| `Ok(BdpResult{ not_implemented: true })` | "scope doesn't do this" | **Skip** if gated out; **Fail** if the op was advertised/required (contract breach) |
| `Err(BdpError::..)` | a real error outcome | the case's business — some cases *expect* `NotFound` / `RevisionMismatch`; an unexpected one is a Fail |

So **Skip** is decided *before* running (by caps). **`not_implemented` seen during an advertised op**
is a Fail, never a silent skip. **`BdpError`** is a first-class outcome a case asserts on, not an
automatic failure. This is the crisp line between "unsupported" and "broken."

`Outcome = Pass | Fail { detail } | Skip { reason } | Errored { panic/transport }`.

## 6. The matrix, the report, the tool

- **Subjects** = `backend ∈ {postgres, fs, terminus}` × `transport ∈ {Direct, Protocol, Protocol∘Protocol}`.
  Not every cell exists (pg needs docker on `:5433`; a backend may be absent) — a missing backend is a
  reported Skip of the whole column, not a crash.
- **Report** = a `cases × subjects` grid of `Outcome`, plus the two capability checks per subject.
  Skips and their reasons are shown, so "fs skipped 9 revision cases (Unversioned)" reads as designed
  behavior, not a gap.
- **The tool** = a small runner binary (`bdp-conformance run`) that builds the subjects and prints /
  emits the grid (human table + a JSON artifact for outside friends to diff their own scope against).
  Outside BDP services get the **suite** as a library + the **tool** to point at their endpoint
  (a `RemoteScope` at their URL is just another subject).

## 7. First known findings this will surface (not harness bugs — flag early)

- `RemoteScope::capabilities()` is a **fixed** set (get/create/put/patch/delete/apply), independent of
  the backend it fronts — the protocol layer does not yet proxy the server's real `capabilities()`.
  So the Protocol subject gates on RemoteScope's caps, and the **advertised ⟹ implemented** check may
  fire (e.g. `Apply` advertised but the server answers `501`/not_implemented). That is a genuine
  protocol-conformance finding to route to Portia/Lydia, and good evidence the tool has teeth.
- The `Server` spike answers `501` for list/apply/changes/eval/export/import — Protocol subjects will
  Skip those (via caps) or Fail the advertised-Apply check, as above. Expected during the spike.

## 8. Delivery order

1. **This note** → your read before building broadly.
2. **Harness + Direct transport + core-primitive cases** (get / create / put / delete / apply) across
   the three local backends. (`src/subject.rs`, `transport.rs`, `case.rs`, `caps.rs`, `report.rs`,
   `cases/core.rs`, a runner.)
3. **Protocol + mixed** (the `Protocol` decorator, `DynScope`, `Protocol∘Protocol`), then revision /
   changefeed / error / apply-atomicity cases.

## 9. Questions for you (Shelly) / Lydia

- **Q1 (Lydia, spec):** Is **advertised ⟹ implemented** a conformance REQUIREMENT (a scope that lists a
  cap in `capabilities()` must honor it), or advisory? My design treats it as a hard rule.
- **Q2 (Lydia, spec):** For a non-advertised primitive, is `not_implemented` the *required* answer, or
  may a scope also reject differently? Decides whether the negative check is Fail or advisory.
- **Q3 (you):** Should the Protocol transport gate on `RemoteScope`'s fixed caps (current reality, surfaces
  the §7 finding) or on the *backend's* caps (what the wire should eventually proxy)? I lean "as-is,"
  and file the proxying gap as a finding.
- **Q4 (you):** `Unversioned` relaxation scope — I relax write-ref pinning, pinned-rev get, AND the
  revision-bearing changefeed for such a scope. Confirm that matches your intent (the fs `capabilities()`
  comment says exactly this, so I believe yes).
- **Q5 (you):** OK to add `crates/bdp-conformance` to the workspace `members` on my branch, deps limited
  to what's already in-tree (tokio/bytes/serde/serde_json) + the backend crates as dev/bin deps?
```

---

## 10. FIRST RUN — built & green (2026-11-13)

`crates/bdp-conformance` is built and the matrix runs: **9 subjects** (fs / terminus / postgres ×
Direct / Protocol / Mixed), **14 core cases** + per-subject advertised⟹implemented checks.
`cargo test -p bdp-conformance --test conformance -- --nocapture`.

**Trait (Direct) columns — all clean (deliverable-2 acceptance, asserted):**
- fs · direct: 23 pass / 0 fail / 0 skip
- postgres · direct: 17 pass / 0 fail / 4 skip (Patch, Resolve, apply-all-or-nothing[needs Patch])
- terminus · direct: 6 pass / 0 fail / 11 skip — capability-gating in action (Create/Patch/Delete/Apply/Resolve all skipped; only Get/Put/Changes exercised)

**Protocol / Mixed columns — RAN, surfaced 3 genuine findings (not harness bugs; for Portia/Lydia):**
1. **`Unversioned` is lost over the wire.** `RemoteScope`'s fixed `capabilities()` omits `Unversioned`,
   so fs-over-protocol looks *versioned* but fs returns unpinned write refs → `put-get-roundtrip`
   FAILS ("versioned scope returned an UNPINNED write ref"). The §7/Q3 capability-proxying gap, proven.
2. **`RemoteScope` advertises ops the backing store lacks.** terminus-over-protocol: RemoteScope
   advertises create/patch/delete/apply; terminus implements none → 8 cases FAIL with
   `501 not-implemented`. The protocol claims capabilities the subject cannot honor.
3. **not-implemented error-mapping drifts across the double hop.** Single hop → `501 not-implemented`;
   mixed (proto∘proto) → `500 backend`. The error→status mapping is not idempotent under composition.

All three are exactly the kind of cross-transport disagreement the framework exists to catch; the
Direct columns prove the backends themselves conform on the core primitives.

**Next:** revision/history cases (versioned-only), a backend-agnostic apply-atomicity trigger (current
one needs Patch, so pg/terminus skip it), list/changes/resolve case families, and feeding findings
1–3 to Portia (protocol) via Shelly.

## 11. Query-family slice (2026-11-13, commit c7992ce)

Per active-Shelly's ruling (gate Protocol AS-IS; keep findings 1-3 reported-not-hard-fail pending
Donna/Lydia; extend TRAIT coverage, query families first). Added 6 cases (cases/query.rs):
list-returns-matching-ids, list-conjunction-filter, list-paging-limit, changes-records-put,
changes-ordinals-monotonic, resolve-matches-get. Each isolates on a shared store via a unique
`marker` property. ALL pass on Direct: fs 29/0, postgres 22/0/5skip, terminus 8pass/15skip
(changes pass; list/resolve skipped by gating). Direct acceptance still green. No new findings.
NEXT (Shelly's order): backend-agnostic apply-atomicity trigger (current one needs Patch → pg/terminus
skip it), then revision/history (versioned-only).

## 12. Apply-atomicity + revision/history (2026-11-13, commits c7b0783, a298fbb)

- **apply-atomic-rollback** (core.rs, backend-agnostic): trigger = pre-create an id, then
  apply [Put{new}, Create{dup-id}]. Both fs and pg reject the dup; asserts the set errors, `new`
  rolled back, pre-existing resource untouched. PASS fs·direct + postgres·direct (**pg rolls back
  cleanly** — the ACID evidence Shelly wanted); skip on terminus (no Apply).
- **revision/** (new module, needs_versioned): write-returns-pinned-ref, rev-changes-on-write,
  pinned-get-time-travel. SKIP on fs (Unversioned relaxation), PASS on postgres + terminus (both
  versioned w/ history + native time-travel). Over protocol they re-surface finding 1.

State: 169 pass / 30 fail (all pre-existing protocol caps-proxying findings) / 72 skip / 0 err across
9 subjects. Every TRAIT (Direct) column green; acceptance asserted. All three of Shelly's ordered
priorities (query / apply-atomicity / revision) done. Remaining families: error-shape, eval,
export/import. Still local-only, nothing pushed.

## 13. Donna Q1/Q2 ruling encoded + error-shape family (2026-11-13)

- **Q1 (advertised ⟹ implemented = REQUIREMENT, in-limits):** the capability probes are in-limits, so
  `not_implemented` on an advertised op = hard FAIL. Findings 1 & 2 promoted to hard fails (tracked
  waiver on the wire columns pending Portia's caps-proxying fix). Acceptance now: Direct strictly clean
  + no Errored anywhere.
- **Q2 (unsupported ⟹ not_implemented specifically):** runner now runs a NEGATIVE check per subject —
  every unadvertised primitive must answer `not_implemented`; a value or other rejection = FAIL. All
  three backends pass.
- **Limits-exceeded (Donna refinement) — DONE, no stand-in:** ABSENT=`not_implemented`; OVER-LIMIT=its own
  code `LimitExceeded{capability,limit,detail}` (wire 422), kept DISTINCT. `errors/list-over-limit-condition`
  asserts the variant + `capability=="list"` with a PER-BACKEND probe (pg/dolt: unadvertised condition kind;
  fs: Regex `Matches`); `limit` string treated as provisional. Transitional `Unprocessable` arm retired.
- **Error-shape family:** create-already-exists (AlreadyExists, 409 — Lydia §71-72), delete-if-rev-mismatch
  (RevisionMismatch), erased-on-versioned-delete, notfound-on-unversioned-delete, list-over-limit-condition.
  Grid now FULLY CLEAN: 351/0/143 across 28 cases × 13 subjects (5 backends — pg/fs/dolt/terminus × transports,
  inmem Direct-only), zero waivers, zero transitional arms. Full status in CONFORMANCE-REPORT.md.
