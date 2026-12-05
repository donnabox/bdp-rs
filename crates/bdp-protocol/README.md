# bdp-protocol

An HTTP binding for the Beads Protocol (BDP): a `BdpService` that exposes any BDP
scope over HTTP, and a `BdpClient` that is itself a BDP scope.

## What it is

`bdp-protocol` binds the shared `BdpScope` trait (defined in `bdp-primitives`,
and implemented by every backend) to the BDP HTTP protocol described in
`core.lumen` Appendix D. It provides two symmetric pieces over that one trait:

- **`BdpService`** wraps any `impl BdpScope` and exposes its primitives over HTTP —
  the URL space, the `/-/` action fence, the discovery floor, the write guards,
  the context headers, the content types, the status codes, and the Problem-code
  vocabulary.
- **`BdpClient`** is a client that *itself* implements `BdpScope`, calling a
  `BdpService` over HTTP. A served scope is therefore drop-in for a local one at
  the same trait.

Both sides share the same wire DTOs, so a local read and a served read of the
same resource return the same shape. That symmetry is the point: the same code
can run directly against an in-process scope or across the network without the
caller seeing a difference.

## Key design points

- **One uniform representation.** The wire is root-addressed and the envelope is
  fixed and closed: a representation is `rep<T>` — `{ id, type, body, … }` with
  `authority`, `metadata`, `provenance`, `createdAt` and `storageClass`
  optional. One shape serves every resource; there is no per-kind discrimination.
- **Actions ride an explicit fence.** A bare `-` segment separates the resource
  id (left) from the action (right): `/{id}/-/revisions`, and at the scope root
  `/-/list`, `/-/create`, `/-/export`, `/-/import`. Ids are free, slash-bearing
  strings, so the fence keeps an id unambiguous from an action.
- **Guards are request-line preconditions, never body.** `ifRevision` rides
  `If-Match` (a strong ETag), `ifAbsent` rides `If-None-Match: *`, and the
  `precondition` filter rides a query parameter. A `put` body is therefore only
  ever the representation and a `patch` body only ever the JSON Patch.
- **Discovery by construction.** Capabilities are read from the wrapped scope and
  served at `GET /sys/capabilities` as a representation; a primitive a scope does
  not advertise answers `405 capability-not-supported`. There is no hand-written
  inventory to go stale.
- **RFC 9457 problem reports.** Faults map to the closed D.9 problem-code
  vocabulary, each with a stable `tag:` problem-type URI. A client branches on the
  machine-readable `code`, not on the HTTP status, since several codes share a
  status.
- **The changefeed is `pull`.** Reading `/sys/changes` is the `pull` operation
  over a well-known channel resource, rather than a separate primitive.

## Status

This crate is a spike — a prototype HTTP binding at BDP v0.2.3 — and is not
published. It covers the core read and write primitives (get, list, create, put,
patch, delete, revisions, export, import) and the `/sys/changes` changefeed with
their guards and problem codes; trait conveniences that are not 0.2.3 primitives
(`resolve`, `apply`) are deliberately not routed.

The `BdpService` transport is a deliberately small, hand-rolled HTTP/1.1 layer
over `tokio` (`Content-Length` framing, one request per connection) — just enough
to exercise the protocol. `BdpClient` uses `reqwest` with `rustls` for TLS and
connection reuse; this crate still composes every request line, decides every
status code, and owns every route, so the dependency carries the transport but
not the protocol semantics.
