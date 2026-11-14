# HTTP binding prototype — recommendation for Lydia

Prototype of Lydia's provisional HTTP binding (RECONCILE §5) in the spike, with a recommendation
she can take (ratified) to Donna. **Not ratified** — the binding is the parked ruling-11 work and
isn't in `bdp.lumen`; this is clean-room exploration against pin b555931c, nothing here touches the
spec or the pin. Backed by working code: `route.rs` (+ unit tests) and the `apply`/envelope
round-trip in `tests/roundtrip.rs` (all green).

## 1. Route disambiguation: **recommend the `:verb` custom-method suffix** (not sub-paths)

The problem (NOTES §C): several ops share one (method, pathItem) pair, so the pathItem alone can't
route. Both candidate conventions were implemented in `route.rs` and BOTH resolve correctly:

| op         | custom-method (recommended)      | sub-path (rejected)            |
|------------|----------------------------------|--------------------------------|
| create     | `POST /{scope}`                  | `POST /{scope}`                |
| list       | `GET  /{scope}`                  | `GET  /{scope}`                |
| apply      | `POST /{scope}:apply`            | `POST /{scope}/apply`          |
| eval       | `POST /{scope}:eval`             | `POST /{scope}/eval`           |
| import     | `POST /{scope}:import`           | `POST /{scope}/import`         |
| export     | `GET  /{scope}:export`           | `GET  /{scope}/export`         |
| get        | `GET  /{scope}/{id}`             | `GET  /{scope}/{id}`           |
| revisions  | `GET  /{scope}/{id}:revisions`   | `GET  /{scope}/{id}/revisions` |
| put/patch/delete | `PUT|PATCH|DELETE /{scope}/{id}` | same                     |

**Why `:verb` wins — a real collision, not a style preference** (proved in
`route::tests::subpath_collides_with_ids_but_custom_method_does_not`):

- Sub-path **steals ids from the resource namespace.** `GET /{scope}/export` is indistinguishable
  from `get` of a resource whose id is `export`; `POST /{scope}/apply` from a child of a resource
  `apply`. Ids are opaque (`type Id is string`, "opaque to clients"), so a scope CAN hold an `export`
  bead — and sub-paths make it unaddressable. The spike's parser has to special-case the reserved
  verbs, which is exactly the leak.
- The `:verb` suffix carries no collision: `:` is outside the id grammar, so `GET /{scope}/export:revisions`
  (revisions of id `export`) and `GET /{scope}:export` (the export op) are cleanly distinct.
- It reads cleaner in code too: one `rsplit_once(':')` gives (resource, method); the sub-path form
  needs a reserved-word table and still can't recover the stolen ids.

Trade-off noted: `:` must be percent-encoded in a literal id that contains one, and some proxies
are fussy about `:` in paths — but neither reintroduces ambiguity. Recommendation stands: `:verb`.

## 2. Envelope → `BDP-*` response headers: **works, recommend adopting**

The `BdpResult` envelope (NOTES §E) splits payload from protocol-meta. Implemented Lydia's scheme —
protocol-meta → `BDP-*` headers, data → body, outcome → status — and the envelope now ROUND-TRIPS
(server emits, client reparses into `ProtocolMeta`; `tests/roundtrip.rs` asserts `BDP-Rev` on
writes/gets and `BDP-Transaction` + `BDP-Head` on `apply`).

| ProtocolMeta field | header            | encoding                                        |
|--------------------|-------------------|-------------------------------------------------|
| `rev`              | `ETag` (quoted)   | the opaque token = the entity validator (RATIFIED) |
| `cursor`           | `BDP-Cursor`      | base64url, no padding (RATIFIED)                 |
| `head`             | `BDP-Head`        | `true`/`false`                                  |
| `transaction`      | `BDP-Transaction` | verbatim                                         |
| `warnings[]`       | `BDP-Warning`     | one header line per warning, `code: detail` (RATIFIED) |

Extends the appendix's existing `BDP-Cause/Provenance/Transaction/Metadata` family (consistent).
`BDP-Rev` was dropped as redundant with `ETag`. All of the above round-trip
(`wire::tests::protocol_envelope_roundtrips_through_headers`).

## 3. Ratified by Lydia (2026-11-13) — folded into the prototype

All four open questions ruled; the spike now matches the ratified form (banked for the eventual
kind-model `bdp.lumen` rev — Donna gates that cut; nothing here touches the pin/spec now).

1. **`rev` → `ETag`: YES.** rev is an ETag by construction (opaque, equality-only, = content hash),
   so emit it as the entity `ETag` → standard HTTP caching + conditional requests, and `--if-revision`
   becomes native `If-Match`/`If-None-Match`. **`BDP-Rev` dropped** as redundant. (Edge case to watch:
   a rev that is NOT the response entity's own — e.g. a multi-subject `apply` — keeps its rev in the
   body, not an ETag; the spike does exactly this.)
2. **`BDP-Warning`: repeated header lines**, one per warning (HTTP multi-value; no comma-ambiguity).
3. **`BDP-Cursor`: base64url, no padding** — URL-safe, so the SAME encoding serves the header and
   the `?after=` query param.
4. **`Location`: ABSOLUTE** — `scope-base-URL + "/" + id`. Scopes are URL-identified so the base is
   known; the spike takes it via `Server::with_public_base`. Relative `/{id}` was the shortcut.

All four are implemented and tested (`tests/roundtrip.rs` asserts ETag-carries-rev + absolute
Location; `wire::tests` asserts the full header round-trip incl. repeated warnings + base64url cursor).

## 4. Capability discovery: **recommend `GET /{scope}:capabilities`** (new, for the conformance ruling)

Donna's advertised⟹implemented ruling requires the wire to faithfully represent a scope's capability
set, so a client/proxy (`RemoteScope`) can advertise exactly what the backing scope does. The spike
adds a discovery endpoint and proxies through it (route + server + client + tests all green).

- **Route:** `GET /{scope}:capabilities` — the custom-method form, consistent with §1 (the `:verb`
  recommendation). `route.rs` also resolves the sub-path `GET /{scope}/capabilities`, with the same
  id-collision caveat as `export` (an id `capabilities` is unreachable under sub-path).
- **Response:** `200` with a JSON array of capability objects — externally tagged, lowercase op keys:
  `[{"get":{"selector":false}},{"apply":{"maxWrites":100,"acyclicity":true}},{"unversioned":{}}]`.
  One object per advertised op; limits are fields (not flattened to booleans); `{"unversioned":{}}`
  is the scope-level no-revision-identity flag whose loss was Connie finding #1.
- **Client proxying:** `RemoteScope::connect` fetches this once and returns it from `capabilities()`,
  **intersected with the ops it forwards**, so the client never advertises what it can't serve.

**For Lydia:** this wants a normative endpoint + response schema in the binding, and spec wording
that a proxy scope's advertised set must match the backing scope's (and that `storageClass` honor
`Unversioned`). The `WireCapability` DTO in `wire.rs` is a concrete first cut of the schema.
