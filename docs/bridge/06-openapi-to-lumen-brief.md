# Brief: OpenAPI → Lumen translator (for Rachel)

**Owner:** Rachel (Lumen transforms) · **Requested by:** Donna · **Code:** Rachel's call
(donnabox/lumen is the natural home) · **Tracked in:** donnabox/bdp-rs `docs/bridge`

## Why

We are tunnelling bd's v0 HTTP operations through BDP `call` ([00-index](00-index.md)). Every
piece of that work derives from one input, bd's OpenAPI spec. A translator that turns that spec
into Lumen gives us:

1. **The shared contract, generated.** One Lumen declaration per v0 operation: its parameters,
   its success type, and its own failure type. Both the bdp-rs service track and the bd client
   track code against it, in place of a hand-written doc.
2. **The first piece of the reflection stack.** Lumen declarations can be published as BDP
   Operation descriptors for discovery. That is the input the reflection-driven CLI projection
   needs, so `bd show xx-foo` can eventually become a `call` automatically.
3. **Typed arguments.** The mechanical tunnel sends query values as strings. Lumen signatures
   let `bd call` and `bdp call` type them.
4. **A generic OpenAPI scope later.** Any HTTP service with an OpenAPI spec could get a BDP
   head the same way.

It is **not** on the hello-world critical path. `rust:v0` v1 reads the OpenAPI directly for the
mechanical fields (operation name, method, path, parameter names). Frontloading it is Donna's
call.

## Input

`internal/httpapi/spec/openapi.v0.yaml` from gastownhall/beads `main` at `c9d5848a9`, pinned:
vendor it with a hash, the same way `rust:v0` will. What the spec contains, measured at that
commit:

- **Format:** OpenAPI 3.0.3, title "bd serve HTTP API".
- **Operations:** 46, each with an `operationId`. Methods: 22 GET, 20 POST, 2 DELETE, 1 PUT,
  1 PATCH. Every operation's success response is `200` with a JSON body.
- **Component schemas:** 101.
- **Parameters:** in the path or the query, plus one header parameter, `Last-Event-ID` on
  `watchEvents`.
- **Request bodies:** all JSON objects with named properties. No operation has a parameter and
  a body member with the same name.
- **Error responses:** `application/problem+json`. Each error response lists its problem codes
  in an `x-bd-codes` array; 45 of the 46 operations do. For example, `claimIssue`'s 409 lists
  `already_claimed` and `not_claimable`.
- **Streaming:** only `watchEvents` (`text/event-stream`).

## Output

Lumen source, deterministic: the same input gives byte-identical output.

1. **Types:** one declaration per component schema, named as the spec names it.
2. **Callables:** one per `operationId`, named verbatim, in a `v0` namespace, so the BDP
   operation path is `v0/<operationId>`.
   - **Parameters:** path and query parameters, plus the request body's top-level members,
     each under its spec name, with its spec type and required/optional status.
   - **Success type:** the `200` response schema.
   - **Failure type:** built from that operation's `x-bd-codes`. This is how one operation
     declares its own error codes.
3. **The HTTP binding as metadata**, so a consumer can rebuild the request without the OpenAPI:
   method, path template, and each parameter's location (path, query, header or body). Core
   already carries this kind of metadata (`/// openapi = { … }` in `core.lumen`).

## Rule: no editorial judgement

The output says only what the spec says. A choice the spec doesn't make is either derived
mechanically or listed below as a decision for Rachel. It is never filled in by taste. Names,
types and groupings come from the spec verbatim, including the spec's own oddities.

## Decisions for Rachel

1. **`fn` or `command`.** Deriving it from the HTTP method (GET → `fn`, everything else →
   `command`) is mechanical, but some POST operations only read (e.g. `batchGetIssues`).
   Method-derived and wrong in places, or something richer?
2. **Failure type shape.** A union of codes per operation, or one shared code set referenced
   by each operation? Each operation's list varies (by status and by operation).
3. **Status codes.** Keep each code's HTTP status in the failure type, or only as binding
   metadata?
4. **`watchEvents`.** Omit it, mark it streaming, or model it as a BDP source (`pull`)?
5. **File layout.** One `v0.lumen`, or one file per contract area like the hand set
   (`issues`, `dependencies`, `config`, `events`, `memories`, `system`)?
6. **Lumen version and syntax.** Your call, given the 0.3.0 changes in flight.

## Done when

1. Output parses (`lumen parse --json`) and is byte-stable across runs (golden file).
2. Operation set equals the spec's: exactly the 46 `operationId`s, none missing, none renamed.
3. Each schema round-trips: lowering the generated types back to JSON Schema matches the spec's
   component schemas, apart from documented differences.
4. Diff against the hand-written oracle, [`induced-v0/`](induced-v0/README.md). It's an
   independent derivation of the same spec, written by hand on 2026-12-05. Every difference
   gets a disposition: a translator bug, a known gap in the hand set, or a deliberate
   difference.
   - Known gaps in the hand set: it lacks `advanceMolecule`, `batchGetIssues`,
     `heartbeatIssue`, `listBlockedIssues` and `reclaimIssues`, and it renames the four memory
     operations.
   - Don't edit the hand set to make the diff smaller; that would destroy it as an oracle.

## Who uses the output

- **`rust:v0` (01b):** later switches its table source from the OpenAPI to this output. Run the
  switch as a cross-check first: both derivations must agree.
- **Discovery and reflection:** `v0/*` Operation descriptors, then the CLI projection.
- **`bd call` (P5):** typed arguments.
