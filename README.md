# bdp-rs

This repository contains reference implementations of the [**Beads Protocol (BDP)**](https://github.com/gastownhall/bdp). It is **not** a normative part of the BDP specification; it exists to exercise and validate the protocol and to give BDP implementors and users a reference to work from.

Any discrepancies between the BDP spec and this repo are defects that need to be addressed. For maximum visibility, please file issues in the [BDP spec repo](https://github.com/gastownhall/bdp), even if you are certain the reference implementation is the one that's wrong. Because these are clean-room implementations built purely from the spec, **bdp-rs conformance bugs are inherently issues that the spec needs to address**.

It is organized around a single Rust trait, **`BdpScope`**, which is the conformance boundary: every storage backend implements it, and the two front ends — a command-line client and an HTTP service — are thin facades over it. A local read and a remote read of the same resource return the same answer, because both run the same trait. That isomorphism — the trait and the HTTP wire being two faces of one surface — is the spine of the whole repo.

## The model

A BDP **scope** holds **resources**: each has an id, a type, a JSON body, and — on versioned
stores — a full revision history. Reads and writes go through a small set of primitives, and a
**changefeed** streams every change.

**Postgres and the in-memory store are event-sourced**: an append-only revision log is the source
of truth, current state and projections are materialized from it, a write is an atomic log-append,
and the changefeed *is* that log. The versioned SQL/graph backends (Dolt, TerminusDB) take their
history from their own native versioning — a commit DAG, a content-addressed layer chain — rather
than a BDP revision log. The filesystem store keeps only current state. What a deployment actually
supports — pinned refs, revision history, retirement semantics — it advertises through
**capabilities**, which clients read rather than assume (`bdp scope`).

## Scopes and stores

A **scope** is a BDP resource store you talk to — concretely, anything that implements the
`BdpScope` trait. You can reach one two ways, and they are **isomorphic** (same trait, same
answers):

- **directly, in-process** — `--store <backend>` drives a local backend with no network in
  between: `fs:<path>`, `pg[:<conn>]`, `inmem:`.
- **over HTTP** — a scope served by `bdp serve` (or any BDP service) is reached by its URL, which
  the CLI remembers with `bdp connect <url>`.

`bdp serve` is what turns a local `--store` backend into an HTTP-served scope, so the two paths are
the same surface seen from either side.

## Crates

**Core**

| crate | what it is |
|-------|------------|
| `bdp-primitives` | the runtime-native `BdpScope` trait and types — the conformance boundary |
| `bdp-jsonpatch` | the shared RFC 6902 (JSON Patch) applier used by `update` |

**Storage backends** — each implements `BdpScope`

| crate | store | versioning | status |
|-------|-------|------------|--------|
| `bdp-postgres` | PostgreSQL, event-sourced | versioned · permanent ids | primary backend |
| `bdp-fs` | filesystem, one file per resource | unversioned · current state (history left to git) | secondary |
| `bdp-inmem` | in-memory, event-sourced semantics | versioned · ephemeral | reference / tests |
| `bdp-dolt` | Dolt — git-for-data, a versioned SQL database | versioned | research |
| `bdp-terminus` | TerminusDB layered triple store | versioned | feasibility spike (get/put) |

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

**The wire is what's normative** — a BDP implementation is judged first on the HTTP responses it
serves. `bdp-crosscheck` is the primary instrument: it validates a running scope's responses (this
repo's or anyone else's) against the spec's generated JSON Schema, sharing no wire code with the
thing it measures. `bdp-conformance` is the shared suite and runner; it can drive a subject over
the protocol (the wire) or directly through the `BdpScope` trait — the excellent *local*
normalization behind that wire. Because the HTTP binding is just the trait served, the two agree
by construction. Lead with the wire; use the trait to normalize.

## Status

**`0.2.3-rc1`.** The core wire is frozen for this release candidate while the model settles; the
CLI and HTTP front ends track it. This is a reference implementation of a specification still
converging on 0.2 — expect the surface to move, and read `bdp scope` rather than assuming what a
deployment supports.

## License

[MIT](LICENSE).
