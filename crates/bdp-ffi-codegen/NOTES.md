# FFI first-test — BdpScope projection reconciliation worklist

Codegen: `bdp-ffi-codegen` (this crate). A canonical **FLAT** projection of core.lumen's Core
primitives → the hand-written `BdpScope` trait. The regen-vs-trait diff *is* the worklist.

**Governance (Shelly):** the write/list deltas are trait-convention calls, decided against
**SEALED** core.lumen. The whole reconciliation is **HELD until the spec freezes** — do NOT
rewrite the trait/backends against a moving spec. **This file is the worklist we EXECUTE at freeze.**
Ownership: trait = Portia (Donna moved it here); reconciliation review = Shelly; projection-binding
law = Lydia; acceptance bar = Donna.

## Projection-binding law (Lydia, 2026-11-17) — EMBODIED in the codegen
1. FLAT is canonical (v0.2); no `{Op}Body` bundling. [See decision #1 — Shelly recommends bundling-as-rule to Lydia+Donna.]
2. `list` → `source<rep<Resource>>` (full reps); ids-only is a `select` projection, not the return shape.
3. `ReadRequest` (read input) ≠ `Page` (pull output); project `ReadRequest` as input, `Page`/`source<T>` as returns.
4. `{ ...: any }` → opaque serde-free `Body`; `IdRoot | Id` → 2-arm sum `RequestedId` (both arms, never flattened).

## The 8 cross-cutting decisions — status + leans
1. **Bundle vs flat** (write payload) — THE central FFI negotiation. Codegen = **FLAT** (Lydia v0.2 law). **Shelly leans: make bundling a CANONICAL rule** — a write op's non-id/non-ifRevision payload fields group into an `<Op>Body` struct — rather than flatten the trait (keeps the trait idiomatic + deterministic). ⚠ Touches **Donna's acceptance bar** ("regen == hand-written MODULO WHITESPACE"; bundle ≠ whitespace) → **OPEN: Lydia (canonical-rule owner) + Donna (acceptance bar).** Codegen stays flat until they rule.
2. **Dropped params** — `put` MUST carry `ifRevision` (Shelly drift #3; trait lags core.lumen); `list.select` kept. HELD to freeze (trait-lag).
3. **`list` result shape** — AGREE canonical `Vec<Representation>` keeping `select`; ids-only was a shortcut. **Cross-BACKEND** impl change (every backend's list projects reps + honors select) → held impl-alignment backlog, not a pure signature tweak.
4. **Read paging** (`ReadRequest` input ≠ `Page` output) — RESOLVED (Lydia law #3).
5. **Param-name abbreviations** (`r`/`target`/`if_rev` → `resource`/`if_revision`) — adopt canonical (Lydia + Shelly agree); execute in the alignment sweep.
6. **Receiver** (`Scope` → `&self`) — RESOLVED (R1); `get` keeps `resource` as first arg (scope implicit in the ref); pending `self:` to make explicit.
7. **capabilities()** — regenerated at seal. Structure (Donna, 2026-11-17) = **{per-op caps + Push(PushCaps)} + {top-level ScopeCapabilities}**:
   - Per-op caps: 14 op/read caps incl. Push + Aliases; Call/Evaluate held for a 2nd pass; `PushCaps{maxBatch?, window?}`.
   - **NEW `ScopeCapabilities` bucket** (scope-wide, not op/pack-tied): `{ storageClasses: set<StorageClass> (durable/ephemerable), revisionModel: versioned|unversioned, +room }`. **`Unversioned` MOVES here**, OUT of the per-op arms — the projection drops Unversioned from op-caps and picks it up in the bucket.
   - **Possible per-cap pack-tag** (Donna deciding): partition op caps by pack (core primitives under `core`). Build so `capabilities()` can carry an optional per-cap pack tag either way (flat-or-grouped is a render choice from one dataset — Shelly's lean).
   - Lydia authoring the GAP-4 form; Shelly to send the frozen `ScopeCapabilities` shape before seal. Regenerable once the form + the physical `Push(PushCaps)` arm land.
8. **Type map** — RESOLVED (Lydia law #4): `{ ...: any }` → `Body`; `IdRoot | Id` → `RequestedId`.

## create/put body split (Shelly AGREE, execute at freeze)
Split `CreateBody(requestedId?)` ≠ `PutBody(ifRevision?)` — the differing payloads make reuse wrong,
and `put` MUST carry `ifRevision`. If decision #1 lands as bundling, these are the `<Op>Body` structs.

## Method-by-method (Core subset, post-rulings)

| op | regen (canonical) | hand-written | status |
|----|-------------------|--------------|--------|
| **get** | `get(&self, resource: &ResourceId, selector: Option<&Selector>) -> Representation` | `get(&self, r, selector) -> Representation` | names only — **MATCH** |
| **patch** | `patch(&self, resource, patch: JsonPatch, if_revision: Option<Rev>) -> ResourceId` | `…(target, patch, if_rev)` | names only — **MATCH** |
| **delete** | `delete(&self, resource, if_revision) -> Rev` | `…(target, if_rev)` | names only — **MATCH** |
| **list** | `list(&self, where_: Option<&ListFilter>, select: Option<&Selector>, request: Option<&ReadRequest>) -> Vec<Representation>` | `list(&self, filter: &ListFilter, page: Page) -> Vec<ResourceId>` | canonical (Lydia #2/#3); ids-only + `Page` + dropped `select` = trait lag → freeze (cross-backend) |
| **export** | `export(&self, where_, select, revisions: Option<bool>) -> Vec<ExportRecord>` | `export(&self, filter, selector, revisions: bool, page: Page) -> Vec<ExportRecord>` | trait adds `page` / required `revisions` — trait lag |
| **create** | `create(&self, requested_id: Option<RequestedId>, type_: PathString, authority: Option<PackageRef>, body: Body, metadata: Option<Metadata>) -> ResourceId` | `create(&self, id: Option<Id>, body: CreateBody) -> ResourceId` | FLAT (Lydia #1); bundling is decision #1 |
| **put** | `put(&self, resource, type_, authority, body, metadata, if_revision: Option<Rev>) -> ResourceId` | `put(&self, target, body: CreateBody) -> ResourceId` | FLAT; put carries `ifRevision`; CreateBody→PutBody split |

## Codegen status
Embodies Lydia's 4 rulings. Two front-ends behind the IR seam: interim source-text parser
(complete/primary) + canonical `lumendoc --to ast` adapter (validated for fn/command; pending
Rachel's `idempotent command` emission for put/delete). Dispatch-table half next. Out of the Core
subset: pull/push/call/cancel/revisions/import/resolve/resolve_alias/changes/apply/evaluate.
