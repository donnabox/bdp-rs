# Trait reconciliation against pin b555931c (item 4)

I now hold the pen on `bdp-primitives` (the `BdpScope` trait). These are the reconciliation
calls Donna/Lydia flagged, each with the spike's evidence and my recommendation. **Breaking**
changes are NOT applied here — they go to the backend owners (Shelly/postgres, Fiona/fs,
Tara/terminus) + Shelly as reviewer first; spec-side items go to Lydia.

Status legend: 🔴 breaking (coordinate before applying) · 🟢 additive (safe) · 📐 spec-side (Lydia).

---

## 1. ✅ APPLIED — WRITE RETURN trimmed to the bare pinned ref  *(Shelly approved, landed 2026-11-13)*
`WriteResult` removed from `bdp-primitives`; `create/put/patch/delete → BdpResult<ResourceId>`,
`apply → BdpResult<Vec<ResourceId>>` (pinned ref, rev = minted revision); create-vs-update reads
from `ChangeEvent.op`. `bdp-protocol` adapted; round-trip green. Backends updating in sync.
Original analysis below.

### (original) 🔴 WRITE RETURN — trim to the bare pinned ref  *(the real ergonomics call)*
**Evidence (spike, NOTES §A):** on the wire the write ops return just `pinned<resource>`;
`WriteResult.created`/`op` have no body home and `put`'s 200 can't carry create-vs-update, so
`RemoteScope` must synthesize them — the remote scope is NOT faithful to the local `WriteResult`.

**Recommendation:** make the base write return the bare pinned ref — e.g.
`async fn put(..) -> Result<BdpResult<ResourceId>, BdpError>` with the new rev in
`protocol.rev` (or a dedicated `pinned` newtype). Expose create-vs-update authoritatively via the
changefeed (`ChangeEvent.op`), not the write return. Matches the spec contract + precision
principle; removes a field the wire can't reproduce.
**Counter (keep `WriteResult`):** local callers get `created`/`op` ergonomically without a
changefeed read. If we keep it, document that it is a *local-only* convenience not reproduced by
remote scopes. → **Shelly's call as reviewer (most impl mileage on the write-set shape).**

## 2. 🔴 / 📐 NAMING — align with the nolinks renames
- `Representation::Resource` is already the generic resource; spec renamed the type `Web`→
  **`Generic`**. Recommend `Representation::Resource` → `Representation::Generic` for 1:1 naming.
  (Note: `Scope::Web` is a *different* thing — the web scope — and stays.)
- Result arms: spec uses `success`/`failure`; trait models this in `CallOutcome` — keep an eye on
  alignment when `call` is mapped.
Breaking (variant rename) → coordinate. The `Web`/`Generic` distinction is 📐 Lydia's to confirm.

## 3. 🟢 REF REFINEMENTS — add the typed layer over `ResourceId`
Spec: `pinned`/`unpinned`/`inscope`/`crossscope`/`webscope` are refinements of `ref<T>`. Trait has
`Ref<T>` (phantom) but no refinements. Adding marker/newtype refinements is **additive** (no
signature change) — safe to land once the write-return shape (which wants `pinned`) is settled, so
I'd bundle them. Precision principle: base signatures stay precise (`pinned`); a non-versioned
scope (Fiona's fs) relaxes to `unpinned` via capability — do **not** weaken base signatures.

## 4. 🟢 STORAGE CLASS — close the Bead gap (NOTES §D)
`Representation::Bead` lacks `storageClass`; the wire `Bead` carries it (server fabricates, client
drops). Either add `storage_class: StorageClass` to the Bead variant (additive) or make it
spec-optional. Recommend adding it to the trait so representations are self-describing per spec.

## 5. Lydia's dispositions (2026-11-13) — routed + classified

**HTTP BINDING (the parked ~250-line binding, ruling 11; Lydia surfacing to Donna).** `pathItem`
is a PROJECTION hint, not the route. **Provisional convention to PROTOTYPE** (not ratified — Donna
rules), RESTful + AIP-style `:verb` custom-method suffixes to break the collisions:
```
GET  /{scope}            list        GET  /{scope}:export         export
POST /{scope}            create      POST /{scope}:apply|:eval|:import
GET  /{scope}/{id}       get         GET  /{scope}/{id}:revisions revisions
PUT/PATCH/DELETE /{scope}/{id}  put/patch/delete
/{asyncResult}, /{channel}  own templates (cancel, pull)
```
→ **DONE → see `BINDING.md`.** Prototyped both in `route.rs`; recommend the `:verb` custom-method
suffix — sub-paths steal ids from the resource namespace (`GET /{scope}/export` ≡ get id `export`);
`:verb` has no such collision (proved by a unit test). `apply` round-trips over `/:apply` in the test.
- **Envelope (NOTES §E):** provisional — protocol-meta → `BDP-*` response headers (`BDP-Rev`,
  `BDP-Cursor`, `BDP-Head`, `BDP-Transaction`, `BDP-Warning`); data → body; outcome → status.
  (Extends the appendix's existing `BDP-Cause/Provenance/Transaction/Metadata` header scheme.)
  → **DONE → see `BINDING.md`.** Implemented the `BDP-*` header mapping; the envelope now
  round-trips (server emits, client reparses into `ProtocolMeta`; test asserts BDP-Rev + BDP-
  Transaction + BDP-Head). Open ratification Qs (ETag-too, warning multiplicity, cursor encoding).

**TRAIT-SIDE (now MY/Shelly's side, not spec changes):**
- 🔴 **#4 streaming vs Vec** — spec is unambiguous: `source<T>` is a cursor-paged STREAM
  (jsonl/SSE via `PullPage`+`Cursor`+`Page`), never a `Vec`. `list`/`changes`/`pull`/`export`
  should return a stream / async-iterator. **Trait fix (breaking) — coordinate like §1.**
- 🟢 **#6 cancel** — the spec HAS `cancel` (returns `pinned<AsyncResult>`); it's just missing from
  the trait. **Add the method** (additive).

**TOOLCHAIN:**
- **#3 stale `bdp-v0.1.openapi.json`** — confirmed NON-authoritative (bdp.lumen markers win).
  Mark it so + regen from the markers; Rachel/Melinda own the projection, Lydia flagging the regen.
