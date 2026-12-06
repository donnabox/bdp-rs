# bdp: `rust:v0` scope — answer `call` by tunnelling to a v0 `bd serve`

**Code:** donnabox/bdp-rs `bridge/integration` · **Depends on:** — · **Unblocks:** 02, 03, hello-world

## Problem

No bdp scope implements `call`. `BdpScope::call` defaults to not-implemented
(`crates/bdp-primitives/src/lib.rs:1865`). We want a BDP head over an unmodified
`bd serve`, with zero Go changes, so any BDP client can reach the beads product.

## BDP protocol

- `call`, `Request`, `Reply`, `Outcome`: [[core.lumen#call]], [[core.lumen#Request]],
  [[core.lumen#Reply]], [[core.lumen#Outcome]].
- A sync scope advertises `CallCaps { async: false }` ([[core.lumen#CallCaps]]).
- Every other primitive is out of scope. They keep their not-implemented defaults.

## Change

1. Add a new crate `bdp-v0` containing `V0Scope: BdpScope`, opened by
   `--scope rust:v0:<v0-base-url>`. Add a `"v0"` arm to `open_store` and the `Backend` enum
   (`crates/bdp-cli/src/main.rs:516-523`).
2. **Translation table generated from bd's OpenAPI spec.** Vendor
   `internal/httpapi/spec/openapi.v0.yaml` from gascity/beads at a pinned commit (pin file +
   hash, like bd's `third_party/bdp/bdp.pin`). A build step emits one row per `operationId`:
   method, path template, path-param names, query-param names (with array-ness), and whether
   there is a JSON body. That gives 46 rows. Nothing is hand-written.
3. **Addressing:** operation path `v0/<operationId>` (e.g. `v0/getIssue`). An unknown
   operation is a pre-dispatch `404` with no `Outcome` ([[core.lumen#call]] dispatch rule).
4. **Arguments to HTTP:** look up each `Request.arguments` name in the row.
   - A path param fills the template.
   - A query param goes into the query string. An array param is sent repeated.
   - Every other argument becomes a member of the JSON body.
   - The spec has no param/body name collisions (checked against main `c9d5848a9`), so this
     never needs a tie-break.
5. **HTTP to Outcome, read from the spec.** Each v0 response declares its problem codes in
   `x-bd-codes` (45 of 46 operations do), so the table also carries each operation's declared
   409 codes.
   - 2xx JSON → `success { value: <body> }`.
   - A 409 whose `code` is in that operation's declared 409 `x-bd-codes` →
     `failure { error: <v0 problem verbatim> }`. These are the operation's own refusals
     (`already_claimed`, `not_claimable`, …) and map onto the operation's declared failure
     type E ([[core.lumen#Signature]] `failure`), which BDP returns as 409
     ([[core.lumen#Outcome]]).
   - Any other problem+json → `fault { problem }`. See the open question.
6. **Capabilities:** advertise `Call(CallCaps { async_supported: false })` only.
7. **Excluded:** `watchEvents` is the spec's only streaming operation (`text/event-stream`),
   so it answers a pre-dispatch `404` here. It belongs to `pull`, later.
8. **Auth:** send no bearer token by default (loopback `bd serve`). An optional token from
   the environment is fine.

## Open question

A `fault`'s `Problem.code` must be a Core code ([[core.lumen#Problem]], closed
[[core.lumen#ProblemCode]]). With domain refusals moved to `failure` (step 5), the codes left
for `fault` are the generic ones: `invalid_argument`, `invalid_cursor`, `unauthenticated`,
`not_found`, `idempotency_expired`, `events_journal_truncated`, `internal`, `busy`,
`db_unavailable`, `events_watch_saturated`. Proposal:
- Map each to a Core code by a fixed table, mostly one-to-one (`invalid_argument` →
  `invalid-parameter`, `not_found` → `resource-not-found`, `unauthenticated` →
  `unauthenticated`); for the rest, use the closest code by status.
- Carry the v0 problem verbatim as an extension member `v0` (Problem is open, `...: any`), so
  bd can recover the exact v0 code.

**Spec note:** a per-operation failure type E exists in core, but nothing yet says how an
OpenAPI service's declared error codes become that E. `x-bd-codes` is a ready-made example of
that lowering.

## Acceptance

- `bdp serve --scope rust:v0:http://127.0.0.1:54321 --bind 127.0.0.1:12345` starts against
  a vanilla `bd serve`.
- Through 02 and 03, `bdp call v0/getIssue --arg id=<id>` returns the issue as
  `success.value`, identical to `GET /v0/beads/issues/<id>`.
- The same holds for the other four hello-world operations: `getContext`, `queryIssues`,
  `getSetting`, `createIssue`.
- A missing id returns `fault`, with the v0 `not_found` problem under `v0`.
