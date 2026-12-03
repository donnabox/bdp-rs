# bdp-rs

A Rust implementation of the **Beads Protocol (BDP)**: versioned, addressable resources with a
changefeed — served over one trait, many stores, one wire.

`bdp-rs` is the reference implementation of the BDP specification. It is organized around a single
Rust trait, **`BdpScope`**, which is the conformance boundary: every storage backend implements
it, and the two front ends — a command-line client and an HTTP service — are thin facades over
it. A local read and a remote read of the same resource return the same answer, because they run
the same trait.

## The model

A BDP **scope** holds **resources**: each has an id, a type, a JSON body, and — on versioned
stores — a full revision history. Reads and writes go through a small set of primitives, and a
**changefeed** streams every change.

The canonical stores are **event-sourced**: an append-only revision log is the source of truth,
current state and projections are materialized from it, a write is an atomic log-append, and the
changefeed *is* that log. Simpler stores (the filesystem backend) keep only current state. What a
deployment actually supports — pinned refs, revision history, retirement semantics — it
advertises through **capabilities**, which clients read rather than assume (`bdp scope`).

## Crates

**Core**

| crate | what it is |
|-------|------------|
| `bdp-primitives` | the runtime-native `BdpScope` trait and types — the conformance boundary |
| `bdp-jsonpatch` | the shared RFC 6902 (JSON Patch) applier used by `update` |

**Storage backends** — each implements `BdpScope`

| crate | store | versioning |
|-------|-------|------------|
| `bdp-postgres` | PostgreSQL, event-sourced | versioned · permanent ids |
| `bdp-fs` | filesystem, one file per resource | unversioned · current state only |
| `bdp-inmem` | in-memory, event-sourced semantics | versioned · ephemeral |
| `bdp-dolt` | Dolt — git-for-data, a versioned SQL database | versioned |
| `bdp-terminus` | TerminusDB layered triple store (feasibility spike) | versioned |

**Front ends** — two facades over the one trait

| crate | what it is |
|-------|------------|
| `bdp-cli` | the `bdp` command-line client: one verb per primitive, any backend, local or remote |
| `bdp-protocol` | the HTTP binding: serves any `impl BdpScope`, with a matching client sharing the wire shapes |

**Conformance & tooling**

| crate | what it is |
|-------|------------|
| `bdp-conformance` | the conformance suite and runner — point it at a scope, it checks and reports |
| `bdp-crosscheck` | validates a served scope's read responses against the spec's generated JSON Schema |

## Quickstart

```bash
cargo build -p bdp-cli        # builds target/debug/bdp
alias bdp=./target/debug/bdp
```

Drive a local store directly — no service required:

```bash
bdp --store fs:/tmp/bdp create --type issue/task --body '{"title":"first"}'
# { "id": "b-00000001" }

bdp --store fs:/tmp/bdp list
bdp --store fs:/tmp/bdp scope          # what this store advertises
```

Or serve a store over HTTP and reach it as a remote scope:

```bash
bdp serve --store inmem: --bind 127.0.0.1:8787 &
bdp connect http://127.0.0.1:8787      # probe, then remember
bdp list
```

The full command set — `--store` spellings, filters, guards, paging — is in
[`crates/bdp-cli/README.md`](crates/bdp-cli/README.md).

## Conformance

`BdpScope` is the boundary a BDP implementation is judged against. `bdp-conformance` is both the
shared test suite and the tool that runs it against any scope. `bdp-crosscheck` independently
validates a running scope's read responses against the JSON Schema the specification generates —
so this implementation, and anyone else's, can be held to the spec rather than to itself.

## Status

**`0.2.3-rc1`.** The core wire is frozen for this release candidate while the model settles; the
CLI and HTTP front ends track it. This is a reference implementation of a specification still
converging on 0.2 — expect the surface to move, and read `bdp scope` rather than assuming what a
deployment supports.

## License

[MIT](LICENSE).
