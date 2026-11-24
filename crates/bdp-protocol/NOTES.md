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

## H. Capability proxying — conformance fix for Donna's advertised⟹implemented ruling
Donna ruled: a scope that **advertises** a capability MUST implement it (`not_implemented` is legal
only when a request exceeds the advertised limits for that op), and an unsupported primitive must
answer `not_implemented` specifically. That makes a client advertising a FIXED, guessed capability
set non-conformant. Connie's findings 1 & 2 became HARD FAILS and are now fixed in the spike:

- **(1) Unversioned lost over the wire.** `RemoteScope.capabilities()` omitted the scope's
  `Unversioned` flag, so an fs scope's unpinned refs (`rev = None`) looked pinned to the client.
  NB the wire already carried `rev = None` faithfully (the server emits `ETag` only when `rev` is
  `Some`; it never synthesizes one) — the loss was purely the **advertisement**.
- **(2) Over-advertising.** `RemoteScope` hardcoded `create/put/patch/delete/apply`, so over e.g.
  a terminus scope (get/put only) it advertised ops the backend lacks → `501` on an advertised op.

**Fix (implemented):** the server exposes the wrapped scope's real `capabilities()` at a discovery
endpoint; `RemoteScope::connect` fetches it once and proxies it, so the wire faithfully represents
the scope — including `Unversioned`. The proxied set is **intersected with the ops `RemoteScope`
actually forwards** (get/create/put/patch/delete/apply + the `Unversioned` flag), so the client
never advertises something it would itself answer `not_implemented` for — the same rule, applied to
the client. A full `RemoteScope` that forwarded every op would proxy the set verbatim.
- Wire: `WireCapability` (externally tagged, lowercase op keys, `{"unversioned":{}}`) mirrors
  `PrimitiveCapabilities`; `#[non_exhaustive]`, so an unknown future variant is dropped, not
  mis-encoded. Limits (e.g. `apply.maxWrites`, `list` condition kinds) ride as fields, not booleans.
- Binding: `GET /{scope}:capabilities` (custom-method; recommendation in BINDING.md §4).
- **For Lydia:** the spec needs (a) a normative capability-discovery endpoint + response schema, and
  (b) wording that a client/proxy scope's advertised set must be faithful to the backing scope. The
  `storageClass` synthesis in §D should likewise honor `Unversioned` (show `versioned:false`).

## I. Distinguished over-limit error — PARKED, design owed to Donna/Lydia
Donna wants `not_implemented` split into two cases a client reacts to differently: **absent** (op not
advertised → fall back, don't retry) vs **limits-exceeded** (op advertised but this request exceeds
its advertised limits, e.g. a batch past `max_batch`, a `List` condition kind not advertised, a
selector when `selector:false` → the op exists, adjust the request). The latter needs its OWN
`BdpError` variant + wire code, NOT `not_implemented`. Tightens the rule: a within-limits refusal of
an advertised op is a hard FAIL; an over-limit refusal is legal but must carry the new code. Full
design (variant + 422/`limit-exceeded` mapping + draft normative wording + coordination plan) is in
`LIMIT-EXCEEDED.md`. Routed to Donna for the ruling; the coordinated `BdpError` change is held until
she rules.

## J. Aliases capability — SUPERSEDED BY rc1; read the note below before the section

**Donna, 2026-11-24: resolve "was no longer needed once we added the sys/aliases prefix to work with
an alias explicitly rather than just having it autoresolve."** rc1 settles it the other way from
this section: `core.lumen#Alias` makes an alias an ORDINARY BEAD at `sys/aliases/{name}`, "managed
entirely through the existing primitives — `put` binds or repoints it, `delete` removes it, `get`
reads it", with the reverse lookup a `list` over that prefix filtered on `target`. The capability
survives as an OVERLAY on id resolution, not an operation: "The primitives are unchanged; only id
resolution carries the extra hop."

So `resolve_alias` is REMOVED from `BdpScope` and the `:resolve-alias` route described below was
never built on the real binding — `/sys/aliases/{name}` already parses as an ordinary
`Route::Get`, which is exactly the explicit addressing Donna names. It cost nothing to carry and it
showed up in no number we report: no backend implemented it, no conformance `Subject` mirrored it,
so it contributed zero grid rows. **A dead trait method is invisible to every measurement** — it
looks identical to a method that is merely unadvertised.

What stayed correct here: the STORAGE ruling (alias-as-bead, no new write primitive) is what rc1
does, and `AliasCaps.indexed` still means something — whether the reverse lookup is cheap.

The section below is kept as the record of what was ruled and built at the time. It is history, not
the current contract.

## J (historical). Aliases capability — landed (resource-model.md §65)
Lydia ruled alias as: STORAGE = alias-as-bead (kind `alias`, content `{name, target: ref}`, name
unique in scope — reuses create/put/patch/delete, NO new write primitive); RESOLUTION = a new
advertised capability. Trait + spike binding landed:
- **Trait (`bdp-primitives`):** `resolve_alias(&self, name: &str) -> BdpResult<ResourceId>`
  (default `not_implemented`) + `PrimitiveCapabilities::Aliases(AliasesCaps { indexed })`. Returns
  the STORED target ref honoring its own pinning (pinned → `target@rev`, unpinned → latest). The
  `get` floor is untouched — get-by-alias is NOT adopted. Non-breaking: a defaulted method + an
  additive capability, so every backend + the CLI still compile.
- **Binding (`bdp-protocol`):** `GET /{scope}:resolve-alias?name=<pct>` → a bare target ref (200),
  or `501` when not advertised (client decodes to `not_implemented`, so a caller drops to the
  universal above-trait fallback `list` kind=alias,name==N + `get`). `aliases` added to
  `WireCapability` (`indexed` hint) and to `RemoteScope`'s forwarded set, so it proxies honestly.
  Tested: pinned alias → `doc-1@rev-7`, unpinned → latest, missing name → 404; cap proxies.
- **Backends (Shelly's wave):** advertise + implement per ability — pg/dolt indexed via the name
  index, fs index-or-scan, terminus as able.
- **Uniqueness — Lydia ruled (§69→§70), wire code LANDED:** (1) the whole `ConstraintViolation`
  family shares ONE problem code **`constraint-violation`** (`409`, the kebab of the enum category);
  the specific constraint is a STRUCTURED discriminator field `constraint` (e.g. `"uniqueness"`), so
  new constraint types ride the same code instead of proliferating codes. Uniqueness carries the
  blessed `property`/`conflictsWith` (the client branch point); cycle/cardinality ride the same code
  with the `constraint` discriminator + detail (richer fields await the Types co-design). NB I
  unified ALL `Conflict` variants under this code (not just uniqueness), since leaving cycle/
  cardinality on `conflict` would be the code proliferation §70 forbids — flagged to Shelly/Lydia to
  confirm the cycle/cardinality discriminator names. (2) Enforcement is the general mechanism, scoped
  to **kind ⊑ alias by kind-path PREFIX**
  (families are dead, §30) — that's backend + kind-path storage (Shelly's query-performs work, which
  reuses the same kind-path column as `isType{exact:false}`), NOT this crate. Wire mapping landed in
  `wire.rs` (`from_error`) + `client.rs` (`error_from` reconstructs it); `uniqueness` code spelling
  to be confirmed against the spec's Problem-code list.
- **§71 guardrails (landed):** `constraint-violation` covers ONLY declared-Types-constraint
  violations (`Conflict`). Two NON-constraint conflicts keep their own codes, verified: (1)
  `revision-mismatch` (412, optimistic concurrency) — a separate `BdpError` variant, never a
  `Conflict`, so untouched. (2) create-fail-if-exists is an EXISTENCE conflict — new variant
  `BdpError::AlreadyExists` → 409 `already-exists`, NOT `constraint-violation` (Lydia leaned this; I
  agree: existence ≠ a declared constraint). pg currently returns `Unprocessable` for create-exists
  (so nothing was mis-swept); it should move to `AlreadyExists` — Shelly owns that pg change. The
  discriminator strings `cycle`/`cardinality` are PROVISIONAL (mirror the enum) until the Types
  co-design finalizes the vocabulary + per-constraint field schemas.
- **BOUNDARY (Lydia):** the full Types-schema REPRESENTATION of a property-uniqueness constraint (how
  `propertiesSchema`/`NamedDecl` declares `unique`, the general constraint vocabulary) is
  kinds-thrust + type-schema co-design WITH DONNA — not pinned, not here. Alias is its first user and
  rides whatever that lands; for now the machinery is reused and enforced generically.
