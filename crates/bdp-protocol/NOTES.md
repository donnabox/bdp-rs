# bdp-protocol — trait ⇄ wire friction notes

The real deliverable of this spike, for **Shelly** (storage/query) + **Lydia** (spec). Every
place the Core `BdpScope` trait (`crates/bdp-primitives`) and the BDP HTTP wire protocol don't
line up. **Validated** by building a working server + `RemoteScope` client and round-tripping
put→get (+create/pinned-get/missing/delete) over real HTTP (`tests/roundtrip.rs`, green).

Spec pin: `gastownhall/bdp` @ `b555931c` — authoritative wire source is the inline `/// openapi`
markers in `specs/bdp.lumen` (see `PIN.md`). Spike coverage = the single-resource core
(get/create/put/patch/delete); scope-level + streaming ops answer `501` (see §F).

---

## A. Write return: `WriteResult` is a superset the wire can't carry  ⟵ the headline finding

Spec: `create`/`put`/`patch`/`delete` all **`return pinned<resource>`** — a bare `{scope?,id,rev}`.
Trait: they return `WriteResult { reference, created, op }` (+ new rev in `BdpResult.protocol.rev`).

Confirmed through the spike:
- **`created`/`op` have no body home.** `created` is only observable via HTTP status (201 create
  vs 200 put); `op` only via the changefeed (`ChangeEvent.op`). The wire body is just the ref.
- **`put` is lossy.** `put` always answers `200` — it cannot tell the client create-vs-update, so
  `RemoteScope::put` must *synthesize* `created=false, op=Update`. **A remote scope cannot
  faithfully reproduce the local `WriteResult`.** (`client.rs::write_result`.)
- **The pinned ref is assembled from two trait places** — `WriteResult.reference` (scope+id) +
  `BdpResult.protocol.rev` (the new revision). The reference's own `rev` is not the carrier.
  (`server.rs::write_result_wire`.)

→ **Reconciliation call (item 4 WRITE RETURN).** Recommend trimming the base write return to the
bare `pinned<resource>` to match the spec + precision principle; surface create-vs-update where
it's authoritative (changefeed). Breaking for all three backends → coordinate. See `RECONCILE.md`.

→ **✅ RESOLVED & LANDED (Shelly approved as reviewer, 2026-11-13).** `WriteResult` removed;
`create/put/patch/delete → BdpResult<ResourceId>`, `apply → BdpResult<Vec<ResourceId>>` (the
pinned ref, rev = minted revision); create-vs-update now reads from `ChangeEvent.op`. `RemoteScope`
reproduces the write return faithfully (no synthesis) — the round-trip test asserts it. Tara
confirmed terminus mints a native revision per write, so pinned-ref-on-write is natural there too.
Backends (postgres/fs/terminus) updating their write methods in sync.

## B. Identity ⇄ URL projection
- `ResourceId` projects to a URL as *scope URL + id*; there is **no concrete path template** in
  the spec — the openapi `paths` object is empty and ops carry only an abstract `pathItem`
  (`resource`/`scope`/`operation`/`asyncResult`/`channel`). The implementer invents the path
  shape. The spike chose `/{id}`, `?revision=` for a pinned get, scope root `/` for create.
- **`Scope::This` has no wire token** — absence of `scope` = the operating scope. `from_trait`
  maps `This → None`, `Web → "web"`, `Named → the name`. (`wire.rs::WireResourceId`.)
- **`id` opacity vs URL-safety.** `Id` is an opaque string but becomes a path segment; the spike
  percent-encodes. Ids with `/` would collide with path structure — unaddressed by the spec.

## C. `pathItem` collisions — multiple ops, one path shape
`create`, `apply`, `eval`, `import` are all **POST on `pathItem="scope"`**; `list`/`export` are
both **GET on `scope`**; `get`/`revisions` are both **GET on `resource`**. The marker alone can't
disambiguate the route — the implementer must add sub-paths. The spike maps POST `/` → create and
leaves the rest `501`. This routing gap should be nailed down spec-side (Lydia).

## D. The generic-resource representation
- **`Representation::Bead` has no `storageClass`**, but the wire `Bead` type carries one. The
  server **fabricates** `{"durable":{"versioned":true}}`; the client **drops** it on decode.
  (`wire.rs`.) Either add `storage_class` to the trait or make it spec-optional.
- `Representation` is `#[non_exhaustive]`; a new variant has **no wire mapping** until this crate
  learns it (spike degrades to an empty Generic). Expected, but worth a conformance note.
- `Generic.body` is `any` on the wire; the trait's `Body` is `Text|Binary`. Binary round-trips as
  a lossy UTF-8 string in the spike (no base64 convention in the spec).
- Provenance `metadata` (per-revision) and Bead/Generic shape differences decode-drop a few fields.

## E. The `BdpResult` envelope has no uniform wire home
`protocol` (rev/cursor/head/transaction/warnings) + `scope` (open backend bag) must scatter to
headers / status / body. The spike carries `rev` as `ETag`/in the ref and **drops** cursor,
warnings, transaction and the scope bag. A wire convention for the envelope is missing.

## F. Ops unmapped in the spike (answer `501`) — mapping questions parked
`list`, `revisions`, `pull`, `apply`, `eval`, `export`, `import`, `call`, `cancel`. Notable:
- **Streaming vs `Vec`.** Trait `changes`/`pull`/`export` return `Vec`; the wire ops stream
  (`application/jsonl`, SSE per `format` header, cursor paging). The `Vec` return can't express
  backpressure/live-follow — a `source<T>`/stream return type is the real shape.
- **Trait `changes` vs wire `pull`.** The trait has a dedicated `changes()`; the spec folds the
  changefeed into `pull` on the well-known `/sys/changes` channel. One is sugar for the other.
- **`apply` write-set.** Trait `apply(&[Write])` ↔ wire `apply` (POST scope). The `Write` enum
  arms (Create/Put/Patch/Delete) line up 1:1 with the schema `bCreate/bPut/bPatch/bDelete` — good.
- **`call` rich `Outcome`.** Wire `call` encodes success/err/fault/async across 200/201/409/202 +
  Location; the trait's `CallOutcome` (Reply|Async ref) is thinner than the spec `Outcome<T,E>`.
- **`cancel`** has no trait method at all (async cancellation unsurfaced).

## G. Resolved since the pre-pin read (good news)
- `patch` is now `patch` (was `update`) — name matches the trait. ✅
- `apply` is now `apply` (was `batch`; batch = sugar) — matches the trait. ✅
- `eval` exists as the query primitive; trait `evaluate` aligns. ✅
