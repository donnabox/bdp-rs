# FFI first-test — BdpScope projection reconciliation worklist

Codegen: `bdp-ffi-codegen` (this crate). A canonical **FLAT** projection of core.lumen's Core
primitives → the hand-written `BdpScope` trait. The regen-vs-trait diff *is* the worklist.
Ownership: trait = Portia (Donna moved trait ownership here); reconciliation review = Shelly;
projection-binding law = Lydia.

## Projection-binding law (Lydia, ruled 2026-11-17) — EMBODIED in the codegen

1. **FLAT is canonical.** The projection takes core.lumen's params as-is; no `{Op}Body` bundling.
   The hand-written `CreateBody` is an impl convenience, not derivable and not a hint. A bundle, if
   ever wanted, must be an explicit named record INPUT TYPE in core.lumen — never a grouping hint. (v0.2: flat.)
2. **`list` → `source<rep<Resource>>` (full reps) is canonical.** ids-only is a `select` projection
   (`ListCaps.selector`), NOT the return shape; the trait's `Vec<ResourceId>` is one selector choice.
   [Open, Donna-only: whether the list FLOOR should be ids-only for cheapness — a core.lumen change; until ruled, reps.]
3. **`ReadRequest` (read input) ≠ `Page` (pull output).** Don't conflate. pull→Page; list/export→source<T>.
   Project `ReadRequest` as the read input type and `Page`/`source<T>` as the respective returns.
4. **Type map:** `{ ...: any }` → opaque serde-free `Body`; `IdRoot | Id` → a 2-arm SUM `RequestedId`
   (project BOTH arms; never flatten to `Id` — that drops the IdRoot prefix-mint arm). [codegen fixed.]

## Method-by-method (Core subset, post-rulings)

| op | regen (canonical) | hand-written | status |
|----|-------------------|--------------|--------|
| **get** | `get(&self, resource: &ResourceId, selector: Option<&Selector>) -> Representation` | `get(&self, r, selector) -> Representation` | names only — **MATCH** |
| **patch** | `patch(&self, resource, patch: JsonPatch, if_revision: Option<Rev>) -> ResourceId` | `…(target, patch, if_rev)` | names only — **MATCH** |
| **delete** | `delete(&self, resource, if_revision) -> Rev` | `…(target, if_rev)` | names only — **MATCH** |
| **list** | `list(&self, where_: Option<&ListFilter>, select: Option<&Selector>, request: Option<&ReadRequest>) -> Vec<Representation>` | `list(&self, filter: &ListFilter, page: Page) -> Vec<ResourceId>` | canonical per Lydia #2/#3; trait's ids-only + `Page` + dropped `select` are **trait lag → close at freeze** |
| **export** | `export(&self, where_, select, revisions: Option<bool>) -> Vec<ExportRecord>` | `export(&self, filter, selector, revisions: bool, page: Page) -> Vec<ExportRecord>` | trait adds `page` / required `revisions` — trait lag |
| **create** | `create(&self, requested_id: Option<RequestedId>, type_: PathString, authority: Option<PackageRef>, body: Body, metadata: Option<Metadata>) -> ResourceId` | `create(&self, id: Option<Id>, body: CreateBody) -> ResourceId` | FLAT canonical (Lydia #1); `CreateBody` bundle is impl-only |
| **put** | `put(&self, resource, type_, authority, body, metadata, if_revision: Option<Rev>) -> ResourceId` | `put(&self, target, body: CreateBody) -> ResourceId` | FLAT; **put drops `ifRevision`** + `CreateBody` reuse — **HELD to freeze** |

## Held to freeze (Shelly owns closing against sealed core.lumen; do NOT churn now)

- **put.ifRevision** — core.lumen specs it; the trait lags (Shelly drift inventory #3). Close at freeze.
- **CreateBody reuse (create vs put)** — create allocates vs put replaces-at-target → the bodies may want
  to diverge (`CreateBody` ≠ `PutBody`). The regen made the payload difference concrete. Shelly decides at freeze.
- **Param-name abbreviations** (`r`/`target`/`if_rev` vs canonical) — incidental; adopt canonical names at freeze.
- **capabilities()** — held for Lydia's GAP 4 (authoring, pending Donna's package-partition nod) + Shelly's §8 shapes.

## Codegen status

Embodies all four rulings. Interim source-text front-end; the swap to `lumendoc --to ast`
(`rachel/lumendoc @ 061e7d7`, now structured) is pending and mechanical via the IR seam. The
dispatch-table half is next (the `ffi.*` map is empty for Core → canonical names from bead-ids).
Out of the Core first-test subset (regen once in scope): pull/push/call/cancel/revisions/import/
resolve/resolve_alias/changes/apply/evaluate.
