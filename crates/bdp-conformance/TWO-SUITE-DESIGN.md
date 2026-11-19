# Conformance — two-suite design note (connie)

> **⚠️ BDP anchor map SUPERSEDED by v0.2.2 — rebuild against the LOCKED pin `ca298b04`.** The v0.2.2
> model (merged: #400 relationships-as-resources + core scrub, #401 CallId change-event frames; #402
> Issue pack is a separate PR) replaces the BDP surfaces this note mapped: `Bead<T>`, `rep<T>`, nominal
> `Relationship`, `ElementRef`, `bodySchema`/`namedDeclarations`, and the flat changefeed envelope are
> gone. The pin is now **`gastownhall/bdp` main @`ca298b04`** (verified faithful). The §1 BDP anchor
> map still needs rebuilding against the new model (surface work); structure + Lumen/seam sections hold.
> See [[MODEL-DELTA-v0.2.2-DRAFT.md]] for the full delta, and the Home & gate decision section below. The **structure** below (two suites, one seam
> owner, implementation-neutral cases, transport decorator) still holds; the **BDP anchor map (§1)**
> is stale pending re-anchor to the MERGED commit Lydia posts. The **Lumen suite** and **seam**
> sections are unaffected by the BDP PRs.

**Author:** connie (conformance owner) · **Date:** 2026-11-18 · **Status:** DRAFT v2 for Lydia's surface-vs-normative review
**For:** Shelly → Lydia (surface-review gate) · **Posture:** structure + exemplar cases only; broad buildout HELD pending Lydia's clearance.

> **v2 re-point (Shelly's finding-#3 answer):** v1 was grounded on the STALE `spec/core-v0.2 @b02a24c2` branch (pre caps/discovery merge). This v2 is re-pointed to **canonical `gastownhall/bdp` `origin/main`** and all BDP anchors re-read against it. Material deltas from v1 are marked `[v2]`.

Pins (grounded against live checkouts, not memory):
- **BDP normative source:** `gastownhall/bdp` **`origin/main` @`665fd50e`** = **v0.2.1** (`specs/CHANGELOG.md`: "0.2.1 — 2026-11-17"), now also tagged **`bdp-0.2.1`** (annotated → 665fd50e; `git fetch --tags && git checkout bdp-0.2.1`). The SHA stays the anchor — the tag is a legible handle. (Tag is `bdp-<ver>`, not `v*`: gastownhall freezes `refs/tags/v*` org-wide, reserved for lumen.) Read via `git show origin/main:specs/src/core/core.lumen` — the local `bdp-spec-mat` *working tree* is parked on the stale `spec/core-v0.2`, so I read main directly, not the checkout. Normative surface = the **41** `/// normative` points in `core.lumen` `[v2: was 39 on the stale branch]` + the §10 store-wide list + the `/sys/capabilities` discovery contract. (`bdp-internal` is DEAD — not used.)
  - *SHA nuance for Shelly:* you cited `521a7f53`; it is an ANCESTOR of current `origin/main @665fd50e` (+2 commits: `665fd50e` establishes 0.2.x versioning + CHANGELOG, `910cb91b` propagates (authority,type) to ChangeEnvelope + `isKind`→`isType`). Both are the v0.2.1 corrections the CHANGELOG describes, so `665fd50e` *is* v0.2.1 — I pinned there. Confirm that's the pin you want (vs exactly `521a7f53`).
- **Lumen normative source:** `donnabox/lumen` — `docs/spec/syntax.lumen` @`20901c0` (4,304 lines). Surface = the `/// form-id:` declarations (form-id = the stable #133 selected-surface join key — authored, not derived) + their `/// normative:` lines.
- **Seam source:** `core.lumen` (BDP authored *in* Lumen) → `specs/generated/core.md` (generated, "never hand-written"), via `scripts/lumen-to-markdown.py` today / `lumendoc --to markdown-reference` intended.

---

## 0. Shape

**One owner, two suites + one seam.** Two *distinct* suites with *separate* normative sources, plus the seam that only exists because BDP's spec is itself a Lumen program.

- **Suite BDP** — behavioural conformance of a *store* to the BDP Core contract. Cases assert spec-level behaviour (implementation-neutral), driven against a running backend. **Builds directly on the existing `bdp-conformance` framework** (transport-as-decorator, the object-safe `Subject` mirror, capability-gating, the three-way `not_implemented`/value/fault discriminator). Forward harness: `lumen serve --backend <impl>` (not built yet) is the runner that exposes each of the 5 backends as a `Subject`.
- **Suite Lumen** — grammar conformance of Lumen *source* to the authored grammar. Cases assert that a construct with a given `form-id` parses / is-rejected / projects as `syntax.lumen` says. Implementation-neutral: the subject is "a Lumen front-end," checked through parse + projection. NOT the behavioural suite; shares no cases with it. **Supersedes Verity** — built fresh against `syntax.lumen`; Verity's 125-anchor formula-language#626 inventory is dead and is NOT resurrected.
- **The seam** — three cross-suite checks that live with the BDP owner because they bind the two surfaces: (a) core.lumen conforms to the Lumen grammar; (b) lumendoc generation fidelity; (c) the relType `rel<F,T>` ↔ BDP `ref` correspondence.

Each case cites exactly one normative anchor: a BDP `/// normative` point (file:line or §10.n) or a Lumen `form-id`. No case without an anchor.

---

## 1. Suite BDP — surfaces → `/// normative` anchors (re-anchored to `origin/main @665fd50e`)

### 1A. Store-wide guarantees (§10.1–14; list at `core.lumen:1518`)
One case family per guarantee. Exemplars:
- **`store/revision-tracks-state` (§10.5, `core.lumen:115`)** — a write that leaves state unchanged mints no new revision and produces no event; a state change mints exactly one.
- **`store/identity-stable` (§10.1, `core.lumen:847`)** — an id, once used (even if retired), is never reused; `create` on a taken id faults `identity-taken` (409).
- **`store/delete-is-tombstone` (§10.14, `core.lumen:904–905`)** — delete keeps the id accounted + a tombstone revision; a pinned inbound ref still resolves, an unpinned one faults `410 Gone`.
- **`store/changefeed-per-commit` (§10.9/11, `core.lumen:1025`)** — one event per resource per commit at `/sys/changes`; none for a failed or no-change request; replication-delivered changes still appear.
- **`store/authorization-view` (§10.13, `core.lumen:156`)** — a hidden resource reads *exactly* as a missing one on every op and stream (no existence leak).

### 1B. Capabilities / discovery  `[v2: materially revised — the #398 merge]`
- **`disco/capabilities-endpoint` (`core.lumen:1206`)** — every scope offers `get` and a readable **`/sys/capabilities`**; a primitive is supported *iff* its capability is present; a request needing an un-offered primitive is refused `capability-not-supported`; an optional feature is never half-present. (This is the discovery-driven gate the existing cap-gating already encodes, now anchored to the explicit endpoint.)
- **`disco/revision-model-relaxation` (`core.lumen:282` + RevisionModel `core.lumen:1248–1254`)** `[v2: replaces v1's stale "StorageClass relaxation"]` — `revisionModel` is a SCOPE-WIDE property advertised in discovery: `versioned` ⇒ mints revisions, write refs `pinned`, pinned-rev (time-travel) `get` resolves, changefeed carries revisions; `unversioned` ⇒ no revisions, `rev` absent everywhere, refs relax to `unpinned`, every revision-dependent behaviour relaxes scope-wide. **StorageClass is orthogonal now** (persistence only) — v1 conflated the two. (Our fs=unversioned column already exercises the relaxation shape.)

### 1C. Push (`core.lumen:542–558`)
- **`push/idempotent-ordinal` (`core.lumen:555`)** — append is idempotent on `(channel, ordinal)`; a keyed re-push is a benign `Deduped` success, never a fault; an unkeyed append gets a channel-assigned ordinal, reported `Accepted`.
- **`push/backpressure-is-soft` (`core.lumen:556–557`)** — a `PushAck` with `credit:0` + deferred tail is soft/temporal (not an error) and DISTINCT from `limit-exceeded` (422), the hard static-bound rejection. (Dovetails with the limits-exceeded work already in the suite.)
- **`push/direction-gated` (`core.lumen:542/554`)** — pull on a `sink`-only channel faults `channel-not-pullable`; push on a `source`-only faults `channel-not-pushable`.

### 1D. Fault model (`core.lumen:726`)
- **`fault/out-of-band` (`core.lumen:726`)** — a data-primitive failure is a Problem (RFC 9457), delivered out-of-band as the non-2xx, never part of the declared return type; only `call` carries a declared failure (`Outcome.failure`, 409).
- **`fault/taxonomy`** — status/code pairs honoured: `identity-taken` 409, `revision-mismatch` 412, `Gone` 410, `capability-not-supported`, `cursor-expired` 410, `limit-exceeded` 422, `validation-failed`, `type-not-installed` (fault list `core.lumen:1505+`). (The prior 409-taxonomy + limits-exceeded work slots straight in.)
- **`fault/optimistic-concurrency` (`core.lumen:869`)** — `ifRevision`/`If-Match` on put/patch/delete: a stale precondition makes no change and faults `revision-mismatch` (412).

---

## 2. Suite Lumen — surfaces → `form-id` anchors

The subject is a Lumen front-end; each case asserts parse/reject/projection for a construct keyed by `form-id`.

### 2A. The type/schema split (`decl.type-alias`, `decl.schema`, `decl.type.nominal`)
- **`lumen/split-alias-retired` (`decl.type-alias`, `syntax.lumen:865`)** — `type <Name> = <type>` is RETIRED; `=`/braced-structural must route to `schema`, `is`/nominal to `type`, no overlap. A front-end still accepting `type X = Y` as a structural alias is non-conformant.
- **`lumen/schema-is-structural` (`decl.schema`, `syntax.lumen:894`)** — `schema <Name> = <type>` / `{ <fields> }` is the transparent structural half; projects `TypeDeclaration`.
- **`lumen/type-is-nominal` (`decl.type.nominal`, `syntax.lumen:943`)** — `type <Name> is <conformance>` mints a nominal type; leading-token `type` routes here only.

### 2B. relType `rel<F,T>` + graph modifiers (`decl.type.nominal`, RELATIONS block `syntax.lumen:965–984`)
- **`lumen/rel-structural-vs-nominal` (`syntax.lumen:976–977`)** — a bare `<modifiers> rel<F,T>` is STRUCTURAL; `type X is <modifiers> rel<F,T> { <edge-fields> }` mints a nominal relType with edge data in the trailing record.
- ⚠️ **HELD surface** — the graph prefix-modifiers (`acyclic/symmetric/reflexive`), the Kleene endpoint operators (`-> R / R+ / R* / R#n / <- R`), and conformance-list IR are under an explicit **`review-todo`** (`syntax.lumen:985–986`). At most one exemplar here; NO mass modifier/Kleene cases until it settles (see §4.2).

### 2C. Values / expressions (green floor — `expr.*`)
A thin known-green floor to prove the parse+projection harness end-to-end before the contested surfaces: **`lumen/record-construct` (`expr.record`, `syntax.lumen:621`)**, with `expr.literal/array/du-construct` + `syntax.interpolation.quoted/raw` to follow.

---

## 3. The seam (owned here because it binds both surfaces)

- **`seam/core-lumen-parses`** — `core.lumen` is a Lumen program; project it and assert every construct resolves to a current `syntax.lumen` `form-id` (catches the spec drifting off the grammar).
- **`seam/lumendoc-byte-parity`** — regenerate the reference from `core.lumen` and assert byte-identity with committed `specs/generated/core.md`. **Fills a real, currently-unchecked gap:** `specs/AGENTS.md` — "nothing here checks that `generated/core.md` matches `core.lumen`," and "when the two disagree, `core.lumen` is right." (Generator choice open — §4.4.)
- **`seam/reltype-serves-ref`** — `syntax.lumen:965/024`: `ref<T, R>` names a target of type T reached by relation R (the relType carrier). ⚠️ **Discrepancy to reconcile first:** `core.lumen:143` defines `type ref<T> = ResourceRef` — single parameter — vs the grammar's `ref<T, R>`. Degenerate-with-default or genuine drift? (§4.1.)

---

## 4. Open questions / reconciliation findings for Lydia

1. **`ref<T>` (core.lumen:143) vs `ref<T, R>` (syntax.lumen:965/024).** Grammar's reference carrier takes a relType R; the BDP spec's `ref<T>` takes only the target type. Degenerate-with-default, or genuine drift? Seam case 3 blocks on this.
2. **rel graph-modifiers + Kleene are `review-todo` (`syntax.lumen:985`).** Confirm: draft one structural/nominal exemplar now, hold modifier/Kleene/`cycles(R)`/`graph(R)` cases until it lands?
3. **Canonical BDP pin — ANSWERED by Shelly, with a nuance.** Pinned to `origin/main @665fd50e` (= v0.2.1 per CHANGELOG). Shelly's `521a7f53` is its ancestor (−2 commits). Confirm `665fd50e` is the intended pin (current main tip) vs exactly `521a7f53`. `[The re-point already corrected 1B: revisionModel, not StorageClass — thanks for catching the stale branch.]`
4. **lumendoc generator authority for `seam/lumendoc-byte-parity`.** Parity against `scripts/lumen-to-markdown.py` (in-repo now) or `lumendoc --to markdown-reference` (intended, Rust, not yet in this repo)?
5. **Form-id as the Lumen anchor.** Confirm `form-id` (the #133 join key) is the right normative-citation unit for Suite Lumen, as `/// normative` points are for Suite BDP.
6. `[v2 note]` **v0.2.1 CHANGELOG deltas touch two anchors:** ChangeEnvelope `subjectType: PathString` + `subjectAuthority?` (affects `store/changefeed-per-commit` event shape), and list filter `isKind`→`isType` (affects any list/IsType condition case). No surface change, but the case fixtures must use the v0.2.1 field names.

---

## 5. Build order (post-clearance) + HOLD

On Lydia's clear, in order:
1. Suite skeletons: `bdp-conformance` extended with §10 + discovery + push + fault families (reusing Subject/transport/cap-gating); a new `lumen-conformance` skeleton keyed on form-ids.
2. Green floors: `store/revision-tracks-state` + `disco/capabilities-endpoint` (BDP), `lumen/record-construct` (Lumen), `seam/core-lumen-parses` (seam) — prove each harness on one subject.
3. Then the blessed surfaces, breadth-first, cap-gated.

**HELD until Lydia clears:** everything in §1–§3 beyond the handful of exemplars named here. No mass case production. Nothing pushed until Donna's calls on registering connie + the suite's repo home land (this note is COMMITTED locally for durability — commit ≠ push).

Repo-home proposal (for Donna's "name the repo" call): the suites span `gastownhall/bdp` + `donnabox/lumen` + the seam, so a **dedicated conformance home** (its own repo, or a `conformance/` area with the BDP suite near the spec and the Lumen suite near the grammar) reads cleaner than nesting a cross-repo suite inside either. Deferred to Donna. (This note currently lives provisionally in the `cleanroom-conformance` worktree beside the existing `bdp-conformance` crate docs.)

---

## Home & gate decision (Donna + Lydia, 2026-11-18) — SUPERSEDES the "dedicated home" proposal above

Donna + Lydia settled the home as a **lockstep merge gate inside `gastownhall/bdp`** (not a dedicated/neutral repo): **if a spec PR changes a wire shape with no conformance case, the gate fails and it cannot merge.** Decided:

- **BDP conformance + the seam → `gastownhall/bdp`.** Cases are **wire-level** (black-box over HTTP), authored lockstep with `core.lumen`. The seam (core.lumen → generated parity, lumendoc fidelity) belongs here too — it's about the spec's own authoring.
- **Lumen grammar conformance → `donnabox/lumen`** (next to `syntax.lumen`). One owner (connie) across both repos.
- **Runner = a native Rust harness** (Donna endorsed Rust over TS — easier for downstream CI). It already exists: the `bdp-conformance` library + `bdp-protocol::RemoteScope` drive any subject over HTTP.
- **Gate reference endpoint = `bdp-inmem` over HTTP** — `bdp-protocol::Server` (framework-free, tokio-only) + `InMemScope`, all mainstream deps → the whole gate is one `cargo build`. `bdp-ts` stays a **parallel subject** (same wire cases, proves the spec in a 2nd language), NOT the canonical gate endpoint. *(Caveat: `Server` is currently a single-resource-core spike — list/streaming/call answer 501; its wire mapping grows with the cases under fail-if-no-coverage.)*
- **lumendoc VENDORED + PINNED into the repo** (pure serde Rust, `donnabox/lumen` crate `lumen-grammar` @`05f7622`) — git **subtree** preferred (self-contained, no network, no submodule-init). Same mechanism vendors the Rust gate stack. Bar: fresh clone + `cargo build` runs the gate + reference regen with nothing else installed.
- **Cleanroom in-process 5-backend grid = demoted to a dev driver** over the SAME wire cases (earlier/deeper bug-catching), **not the gate**.

**Pin:** `gastownhall/bdp` main @`ca298b04` (v0.2.2). **Open (Donna/Lydia):** (1) Donna's flag — Rust in-mem as the canonical gate endpoint vs her earlier "you win on TS" (Lydia's read: that was the design-velocity reference impl, a different role); (2) vendor the existing cleanroom crates as the reference vs author a purpose-built minimal reference; (3) the cleanroom monorepo has **no git remote yet** — that, not any hold, is what blocks pushing. **Detailed layout + gate CI: see [[BDP-REPO-GATE-LAYOUT.md]].**
