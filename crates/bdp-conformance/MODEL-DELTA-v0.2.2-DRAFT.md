# BDP model delta — v0.2.1 → v0.2.2 (draft) · absorption note (connie)

**Status:** ✅ ANCHORED + VERIFIED against the LOCKED pin **`gastownhall/bdp` main @`ca298b04`**
(v0.2.2; the #401 merge on #400 — both rel-as-resource + core scrub and change-event frames landed).
Verified 2026-11-18: `rep<T>` absent (0 occurrences), `rel<F,T>`/`CallEnter`/`CallLeave`/`CallId`/
`PackageElementRef` present — this delta is faithful to the merged spec. (Originally absorbed from the
draft tips; the shapes landed unchanged.)
**Author:** connie (conformance owner) · **Date:** 2026-11-18
**Relayed task (Donna → Lydia → me):** absorb the new BDP model now; build the COMPLETE
conformance suite; **PIN the suite to the MERGED commit, not these draft tips.** Lydia posts the
merge pin here once Donna merges (holding for Brian's review). This note is what I absorbed; it is
not a re-anchor of [[TWO-SUITE-DESIGN.md]] and it authorises no case buildout.

## Update — corrections since first absorption (2026-11-18, via Shelly)
Three facts changed after I wrote this; the MODEL sections below still hold, these refine the framing:
1. **Version ships as `0.2.2`, not `v0.3`.** "v0.3" was my own placeholder for the baseline+1; the
   spec bump is **0.2.2**. Title/filename corrected to match.
2. **MERGED + PINNED: `gastownhall/bdp` main @`ca298b04`** (v0.2.2). #400 (rel-as-resource + scrub)
   and #401 (change-event CallId frames) are both landed; `ca298b04` is the #401 merge commit on #400.
   #402 (Issue pack) is a SEPARATE PR (not in this pin). The suite anchors here; the earlier `@85450ed`
   hold is lifted.
3. **F1 is RESOLVED.** Lydia verified and fixed #402's op returns to by-value (dropped `rep<T>`),
   pushed as **`b4ac7a7a`** on `lydia/issue-model-commands`; my catch credited. F2/F3 remain mine /
   Lumen-scrub, non-blocking, logged both sides.

## Draft tips read (UNPINNED — do not key cases to these)
All three are OPEN drafts off `gastownhall/bdp` `main`, mergeable, Lydia's branches:
- **#400** `lydia/rel-as-resource` @ `0f90835401b9cf0f648cc7c45c6e9c7e8b3b600f` — relationships are
  resources; computed properties revision-transparent; the core-model scrub.
- **#401** `lydia/change-event-callid-frames` @ `7cc2bf872e3b0ae91a0618bac63ae4932f545116` —
  change-event correlation: `Frame`→`CallId`, Cause/CallId/Transaction, `CallEnter`/`CallLeave`.
- **#402** `lydia/issue-model-commands` @ `50324b18c189e8692ba3704f4757a026c5bfbf2c` — the Issue +
  Dependency pack on the resource/rel model; issue commands.

Prior baseline (what this supersedes): `origin/main @665fd50e` = v0.2.1, tag `bdp-0.2.1`.

---

## A. Core-model scrub (#400, overlaps into #401)
- **`rep<T>` REMOVED.** `T` itself is the by-value representation; `get` turns a `ref<T>` into a
  `T`. Call sites now return by value: `get -> Resource`, `list -> source<Resource>`,
  `revisions -> source<Resource>`, `Created.representation: Resource`,
  `ChangeContent.full { representation: Resource }`, `ExportRecord = ExportBegin | Resource | ExportEnd`.
- **`Bead<T>` REMOVED as a constructor.** A bead is `type X is Resource { fields }`; the firewall is
  the DEFAULT of a `Resource { fields }` refinement (`Resource { fields } ≡ Resource<XBody>` — the
  fields become the subtype's `body` schema, never new envelope fields). The definitional beads are
  now `is Resource { body: … }`: `TypeBead`, `ChannelBead`, `OperationBead`, `AsyncResultBead`,
  `PackageBead`. "Bead" = a Resource whose `authority` is a package; "content" = a media-type `type`
  + raw `body` (the complement). Authority discriminates (package⇒bead, registry⇒content); still optional.
- **nominal `Relationship` type dropped** → replaced by rel-as-resource (§B).
- **`ElementRef` → `PackageElementRef`.** `TypeRef`/`OperationRef`/`ChannelRef` remain aliases to it.
- **TypeDef body:** `bodySchema: namedDeclarations` → `properties: [ PropertyDeclaration ]`.
  `namedDeclarations` REMOVED. New:
  - `PropertyDeclaration = { name, type: BeadSchema, computed?, initOnly?, serviceManaged?, readOnly? }`
    — at most one access mode.
  - `ParameterDeclaration = { name, type: BeadSchema, required? }` — operation params; a default is
    a CLI surface hint, NOT a core concern. `Signature.parameters: [ ParameterDeclaration ]`.

## B. Relationships are resources — NEW §1.7 (#400)
`type rel<F, T> = Resource { source: ref<F>, target: ref<T>, ...: any }`
- A relationship **IS a resource** (a bead): own identity, revision history, provenance. Body is
  implicit — `source`/`target` are not written; `{ edge-fields }` are ordinary body properties, not a
  second "edge metadata" bag.
- **Revision independence:** changing a property mints a new rev of the *relationship*; creating or
  deleting a relationship does **NOT** touch either endpoint's revision.
- A relationship is a valid **reference target**; its endpoints MAY themselves be relationships.
- **Reference integrity by KIND of reference:** `source`/`target` are **STRUCTURAL** (a scope cascades
  an endpoint's retirement to the relationship, or restricts the retirement while it stands — a
  relationship never outlives a structural endpoint). A reference that only points AT a resource (a
  note, an annotation) is **SOFT** (tolerates a retired target; resolves to its tombstone).
- **`unique`** (uniqueness modifier): keys the relationship by natural key (`source`, `target`) and
  derives its id deterministically — the same logical relationship resolves to one id in every
  replica; a same-key re-add is an upsert. Without `unique`: surrogate id, several over the same pair
  coexist. The relationship `type` is **NOT** part of the natural key.
- **Graph modifiers** constrain the relation as a whole: `acyclic` (a DAG; implies irreflexive),
  `symmetric`, `reflexive`; default is irreflexive. Reachability/traversal = a corelib surface, not Core.
- Declaration form: `type X is <modifiers> rel<F, T> { <edge-fields> }` (nominal; trailing record is
  the body) or a bare `<modifiers> rel<F, T>` (same shape, no nominal identity).

## C. Computed / revision-transparent — NEW §1.8 (#400)
`computed` is a **body-property modifier** (sibling to `initOnly`/`serviceManaged`/`readOnly`), NOT a
type. A `computed` field is DERIVED (pure function of authored state) and revision-transparent:
mints no Rev and emits no ChangeEvent on a computed-only change, excluded from the content hash,
surfaces read-only (a write setting it is ignored). Storage unspecified (recompute or cache).
**OPEN:** the exact grammar by which `computed` + the access-mode modifiers attach to a field is
settled with that modifier family in the **Lumen scrub**.

## D. Change-event / correlation reshape (#401)
- **`Frame` → `CallId`.** Three distinct correlation tiers: **`Cause`** (one initiation; `causedBy`
  → parent cause), **`CallId`** (one call, a node in the call tree; `calledBy` → parent call),
  **`Transaction`** (one atomic commit; propagated by enlistment — Required/RequiresNew/detach;
  crossing a scope forces a new one). Request/Reply/AsyncResult: `calledBy: CallId`, `callId` (was
  `frame`). `Transaction` is now **always present** on the envelope (for a read's frame it is the OCC
  snapshot).
- **`ChangeEvent` union gains `CallEnter` / `CallLeave`:** `union { Created, Updated, Deleted,
  CallEnter, CallLeave }`. The frame arms bound an operation on the feed (open carries the operation,
  close the outcome). **Emitted for an UNSAFE or unspecified operation only** (the `safe` marker on
  `Operation` is the gate); a safe op makes no change and leaves no frame (its boundaries are read
  from the Request/Reply pair, which carries the same callId/cause/transaction + outcome). An unsafe
  op that changes nothing is still visible — its enter/leave bracket zero resource events; a read
  leaves the feed untouched.
- **Envelope split:** `ChangeEnvelope` = `ordinal, at, transaction, cause?, causedBy?, callId?,
  calledBy?` (no subject). New `ResourceChange = { ...ChangeEnvelope, subject, subjectType?,
  subjectAuthority? }`. Resource arms spread `...ResourceChange`; frame arms spread `...ChangeEnvelope`.
- **OPEN:** the wire discriminator for the DU is a `kind` field = the arm identifier lowercased
  (`created` … `call-leave`), NOT the `type` kind-path — deferred to the Lumen scrub; tag field not
  written yet.

## E. Issue pack — worked example + pack-suite seed (#402)
- `type Issue is Resource { … }` (bead via firewall). `owner`/`assignee` are native strings, NOT refs.
- **Computed projections** `isBlocked: bool { computed }`, `blockedByCount: number { computed }` over
  the Dependency graph — the canonical §1.8 revision-transparent example. Labels/comments are
  rev-neutral annotation resources that point AT the Issue (soft refs), not fields.
- `abstract type Dependency is unique rel<Issue, resource> { createdBy?, threadId? }`; subtypes
  `Blocks is Dependency, acyclic rel<Issue, Issue>` (narrows `target` resource→Issue, adds `acyclic`),
  `ConditionalBlocks`, `RepliesTo`.
- Commands derive from the model; generic verbs (create/show/list/update/delete/count/query) ARE the
  core primitives (rendered, not redefined). `dep add`/`dep remove` create/delete (tombstone) a
  Dependency; `unique` makes same-key re-add an upsert.
- Traversal surface: `root -> Blocks+` (Kleene), `cycles(Blocks)`, graph projections — corelib.

---

## F. Reconciliation findings (for the merge + Lydia) — the payload of this pass
1. **[RESOLVED — Lydia, #402 @`b4ac7a7a`] #402 used `rep<T>`, which #400 removes — the draft tips were inconsistent.** Every issue-pack
   return is by-reference-representation: `listReadyWork`/`listBlockedIssues`/`listRelatedIssues`/
   `getDependencyTree`/`listDependencyCycles` → `[ rep<Issue> ]`, `getContext`/`getStats` →
   `rep<Resource>`, `claim*`/`close*`/`reopen*`/… → `rep<Issue>`, `addDependency`/`listDependencies`/
   `listBlockingAnnotations` → `rep<Dependency>`, `removeDependency -> Rev`. Under #400 these must
   become by-value (`[ Issue ]`, `Resource`, `[ Dependency ]`). **The merge resolves this; a case keyed
   on return representation is ambiguous until then.** This is the concrete reason to pin to the merge.
2. **Lumen-grammar questions the model surfaces** (owned by the Lumen scrub — they land in the LUMEN
   suite, not BDP): (a) `computed` + access-mode modifier attachment grammar (§1.8 "Open"); (b) whether
   a refinement may narrow a parent rel's endpoints and add a graph modifier (`Blocks is Dependency,
   acyclic rel<Issue, Issue>`, #402 "OPEN"); (c) the rel graph modifiers `unique`/`acyclic`/`symmetric`/
   `reflexive` and the Kleene/traversal endpoints (`-> R+`, `cycles(R)`, `graph(R)`) — still HELD under
   the `syntax.lumen` review-todo my `lumen/rel-structural-vs-nominal` exemplar already flagged.
3. **ChangeEvent wire discriminator** (`kind` field, arm id lowercased) is deferred to the Lumen scrub —
   any changefeed event-shape case that asserts the tag must wait on it.

## G. Impact on existing committed artifacts
- **[[TWO-SUITE-DESIGN.md]] (v2, pinned 665fd50e):** its BDP *anchors* are superseded — `Bead<T>`,
  `rep<T>`, nominal `Relationship`, `ElementRef`, `bodySchema`/`namedDeclarations`, and the flat
  changefeed envelope (subjectType/subjectAuthority now on `ResourceChange`). The *structure* stands:
  two suites, one seam owner, implementation-neutral cases, the transport decorator + Subject mirror +
  cap-gating. **Re-anchor the whole BDP-surface map on the merge pin.** Banner added at its head.
- **`lumen/rel-structural-vs-nominal` (Lumen suite, pinned `syntax.lumen @20901c0`):** tests the Lumen
  GRAMMAR's structural-vs-nominal split via lumendoc — a DIFFERENT normative source from the BDP PRs.
  #400–#402 are BDP model, not Lumen grammar, so the exemplar's pin is **unaffected**; it stays valid
  (modifier-free forms). It no longer needs any "nominal Relationship" framing (that BDP concept is
  gone — the exemplar never relied on it). Revisit the modifier/Kleene cases when the Lumen scrub (F2)
  settles.
- **`seam/lumendoc-parity.sh`:** mechanically unaffected (byte-parity harness); its pin moves to the
  merge commit with the rest. The seam is now MORE central — rel-as-resource IS authored in Lumen
  `rel<F,T>`, and #402 is the worked example of BDP-authored-in-Lumen conforming to the grammar.

## H. Hold posture (unchanged)
Absorb + this provisional delta only. **No pin to draft tips, no case buildout, no push, no spec
touch; route through Shelly, not Lydia directly.** Next action is Lydia posting the merge pin → then:
re-anchor [[TWO-SUITE-DESIGN.md]] to it, fold in F1–F3, and build the complete suite.
