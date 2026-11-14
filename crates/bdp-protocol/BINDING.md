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

| ProtocolMeta field | header            | encoding                                  |
|--------------------|-------------------|-------------------------------------------|
| `rev`              | `BDP-Rev`         | the opaque token verbatim                  |
| `cursor`           | `BDP-Cursor`      | percent-encoded (opaque bytes) — see Q3    |
| `head`             | `BDP-Head`        | `true`/`false`                            |
| `transaction`      | `BDP-Transaction` | verbatim                                   |
| `warnings[]`       | `BDP-Warning`     | `code: detail` joined by `; ` — see Q2     |

Extends the appendix's existing `BDP-Cause/Provenance/Transaction/Metadata` family (consistent).

## 3. Open questions for ratification (Donna/Lydia)
1. **`rev` also as `ETag`?** HTTP caching/`If-None-Match` wants the rev in `ETag`; the spike uses
   `BDP-Rev` only. Recommend emitting BOTH (ETag for HTTP machinery, BDP-Rev as the canonical BDP field).
2. **Multi-valued `BDP-Warning`:** repeated header lines (HTTP-idiomatic) vs one joined value
   (spike's choice). Repeated lines are cleaner; pick one normatively.
3. **`BDP-Cursor` encoding:** cursor is opaque bytes — percent-encoding (spike) vs base64url. base64url
   is the safer default for arbitrary bytes in a header.
4. **`Location` on create:** spec wants an absolute `AbsoluteHttpUrl`; the spike emits a relative
   `/{id}` because the scope doesn't carry its own base URL. The server needs its public scope URL
   (discovery?) to emit an absolute Location.
5. **Custom-method grammar:** confirm `:verb` (AIP style) over `/{resource}:verb` edge cases
   (e.g. a `:` inside an id must be percent-encoded).
