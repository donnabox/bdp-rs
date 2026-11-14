# Trait reconciliation against pin b555931c (item 4)

I now hold the pen on `bdp-primitives` (the `BdpScope` trait). These are the reconciliation
calls Donna/Lydia flagged, each with the spike's evidence and my recommendation. **Breaking**
changes are NOT applied here — they go to the backend owners (Shelly/postgres, Fiona/fs,
Tara/terminus) + Shelly as reviewer first; spec-side items go to Lydia.

Status legend: 🔴 breaking (coordinate before applying) · 🟢 additive (safe) · 📐 spec-side (Lydia).

---

## 1. 🔴 WRITE RETURN — trim to the bare pinned ref  *(the real ergonomics call)*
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

## 5. 📐 Spec-side items for Lydia (no trait change)
- **Path templates (NOTES §B/§C):** the openapi `paths` is empty; ops carry only abstract
  `pathItem`s, and `scope`/`resource` collide across ops (create/apply/eval/import all POST scope;
  list/export both GET scope; get/revisions both GET resource). The concrete route disambiguation
  needs to be normative, not implementer-invented.
- **Stale `bdp-v0.1.openapi.json`** still has Links + all-POST bead endpoints; it contradicts the
  nolinks markers. Either regenerate it from the markers or mark it non-authoritative.
- **Streaming return shape (NOTES §F):** `list`/`changes`/`pull`/`export` as `source<T>`/stream vs
  the trait's `Vec` — the `Vec` can't express live-follow/backpressure/cursor paging.
- **`BdpResult` envelope wire convention (NOTES §E):** where do `protocol`/`scope` meta go
  (headers? body? status?) — currently each implementer guesses.
- **`cancel` has no trait method** (async cancellation unsurfaced).
