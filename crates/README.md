# crates

The `bdp-rs` workspace. Everything is built around one trait — **`BdpScope`**, defined in
[`bdp-primitives`](bdp-primitives/) — which is the conformance boundary: every storage backend
implements it, and both front ends (a CLI and an HTTP service) are facades over it, so a local
read and a remote read of the same resource return the same answer.

## Core

- [`bdp-primitives`](bdp-primitives/) — the runtime-native `BdpScope` trait and types; the boundary every backend implements.
- [`bdp-jsonpatch`](bdp-jsonpatch/) — the shared RFC 6902 (JSON Patch) / RFC 6901 (JSON Pointer) applier used by `update`.

## Storage backends (each implements `BdpScope`)

- [`bdp-postgres`](bdp-postgres/) — PostgreSQL, event-sourced; versioned, permanent ids.
- [`bdp-fs`](bdp-fs/) — filesystem, one file per resource, current state only; unversioned.
- [`bdp-inmem`](bdp-inmem/) — in-memory, event-sourced semantics in RAM; ephemeral.
- [`bdp-dolt`](bdp-dolt/) — Dolt (git-for-data: a versioned SQL database).
- [`bdp-terminus`](bdp-terminus/) — TerminusDB layered triple store; feasibility spike.

## Front ends (facades over the one trait)

- [`bdp-cli`](bdp-cli/) — the `bdp` command-line client; one verb per primitive, any backend, local or remote.
- [`bdp-protocol`](bdp-protocol/) — the HTTP binding; serves any `impl BdpScope`, with a matching client sharing the wire shapes.

## Conformance & tooling

- [`bdp-conformance`](bdp-conformance/) — the conformance suite and runner: point it at a scope, it checks and reports.
- [`bdp-crosscheck`](bdp-crosscheck/) — validates a served scope's read responses against the spec's generated JSON Schema.

Each crate carries its own README with the details.
