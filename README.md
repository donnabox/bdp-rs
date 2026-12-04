# `bdp-rs`: BDP Reference Implementation

This repository contains reference implementations of the [**Beads Protocol (BDP)**](https://github.com/gastownhall/bdp). It is **not** a normative part of the BDP specification; it exists to exercise and validate the protocol and to give BDP implementors and users a reference to work from.

Any discrepancies between the BDP spec and this repo are defects that need to be addressed. For maximum visibility, please file issues in the [BDP spec repo](https://github.com/gastownhall/bdp), even if you are certain the reference implementation is the one that's wrong. Because these are clean-room implementations built purely from the spec, **bdp-rs conformance bugs are inherently issues that the spec needs to address**.

The reference implementation is organized around a single Rust trait, **`BdpScope`**, which is the conformance boundary: every storage backend implements it. The BDP HTTP wire is its mirror image — `BdpService` serves any `impl BdpScope` over HTTP, and `BdpClient` consumes that wire and is itself a `BdpScope` — so a local read and a served read of the same resource return the same answer, because both run the same trait. That isomorphism — the trait and the HTTP wire being two faces of one surface — is the spine of the whole repo.

## What's in this repo?

- **Storage backends** — independent implementations of BDP's resource model. Three track the current spec: PostgreSQL, filesystem, and in-memory; a Dolt backend and a TerminusDB spike sit alongside them.
- **The BDP HTTP wire** — `BdpService` exposes any backend over the BDP HTTP protocol, and `BdpClient` speaks it back as the same trait.
- **The `bdp` CLI** — one command-line tool to drive all of it, against a local backend or a served scope.
- **Conformance & cross-check tooling** — to hold any implementation, this one or anyone else's, to the spec.

## BDP-RS Architecture

The **`BdpScope`** trait, in the [`bdp-primitives`](crates/bdp-primitives) crate, is an in-memory abstraction for BDP that every implementation in this repo is built on. It is designed to be isomorphic with [BDP's core model](https://github.com/gastownhall/bdp): one place to test and wire everything, independent of the transport.

The translation of that trait to and from the BDP HTTP protocol lives in the [`bdp-protocol`](crates/bdp-protocol) crate — `BdpService` serves any `impl BdpScope` as an HTTP service, and `BdpClient` speaks to any service as if it were the trait again. Because both ends run the same trait, a local read and a served read of the same resource return the same answer.

You point the `bdp` CLI at a scope with one flag, `--scope <uri>`, and the scheme says which kind:

- **a service over HTTP** — `--scope http(s)://host[/prefix]`, or remembered with `bdp connect`
- **a local backend**, driven in-process — `--scope rust:<backend>`: `rust:fs:<path>` · `rust:pg[:<conn>]` · `rust:inmem:`

Both are the same `BdpScope` trait with a different scheme in front, so every command treats them alike — that one flag *is* the isomorphism. The per-backend URL detail lives in [`crates/bdp-cli/README.md`](crates/bdp-cli/README.md).

**The `rust:` scheme is not part of BDP.** It is this reference implementation's way of driving a backend *in-process, without a socket* — a convenience for development and testing, not a protocol. A `rust:` backend is reached only through the Rust trait; it is never a BDP service and is never spoken to over the wire. **BDP is the HTTP protocol**; `rust:` is an implementation detail of this repo. To expose a backend as a real BDP service, run `bdp serve` and talk to it over HTTP like any other.

```bash
cargo build -p bdp-cli && alias bdp=./target/debug/bdp

# talk to a service, and remember it as the default
bdp connect http://127.0.0.1:8787
bdp list
bdp list --scope https://bdp.example.com          # override for one command

# drive a local scope directly, in-process — no service needed
bdp --scope rust:fs:/tmp/bdp create --type issue/task --body '{"title":"first"}'
bdp --scope rust:inmem: list
```

`bdp serve` turns any scope into an HTTP service: `BdpService` (from `bdp-protocol`) wraps it and listens. `--bind` is the socket; `--base-url` sets the public URL to advertise in self-links (for TLS or behind a proxy), defaulting to the bind address.

```bash
bdp serve --scope rust:inmem:      --bind 127.0.0.1:8787
bdp serve --scope rust:fs:/tmp/bdp --bind 127.0.0.1:8787
bdp serve --scope rust:pg          --bind 127.0.0.1:8787 --base-url https://bdp.example.com
```

## Crates

**Core** — the trait and the wire

| crate | what it is |
|-------|------------|
| `bdp-primitives` | the runtime-native `BdpScope` trait and types — the conformance boundary |
| `bdp-protocol` | the BDP HTTP wire, both halves: `BdpService` serves any `impl BdpScope`, and `BdpClient` consumes it as the same trait |

**Storage backends** — each implements `BdpScope`

Postgres and the in-memory store are **event-sourced**: an append-only revision log is the source of truth, current state and projections are materialized from it, a write is an atomic log-append, and the changefeed *is* that log. The versioned SQL/graph backends (Dolt, TerminusDB) take their history from their own native versioning — a commit DAG, a content-addressed layer chain — rather than a BDP revision log. The filesystem store keeps only current state. What a deployment actually supports — pinned refs, revision history, retirement semantics — it advertises through **capabilities**, which clients read rather than assume (`bdp scope`).

| crate | store | versioning | status |
|-------|-------|------------|--------|
| `bdp-postgres` | PostgreSQL, event-sourced | versioned · permanent ids | primary backend |
| `bdp-fs` | filesystem, one file per resource | unversioned · current state (history left to git) | secondary |
| `bdp-inmem` | in-memory, event-sourced semantics | versioned · ephemeral | reference / tests |
| `bdp-dolt` | Dolt — git-for-data, a versioned SQL database | versioned | research |
| `bdp-terminus` | TerminusDB layered triple store | versioned | feasibility spike (get/put) |

**Front end** — a client over the one trait

| crate | what it is |
|-------|------------|
| `bdp-cli` | the `bdp` command-line client: one verb per primitive, any scope, local or served |

`bdp-jsonpatch`, a small RFC 6902 (JSON Patch) applier, is a shared dependency — the storage backends and the wire use it to apply `update` patches — not a surface of its own.

**Conformance & tooling**

| crate | what it is |
|-------|------------|
| `bdp-conformance` | the conformance suite and runner — point it at a scope, it checks and reports |
| `bdp-crosscheck` | validates a served scope's read responses against the spec's generated JSON Schema |

## Conformance

**The wire is what's normative** — a BDP implementation is judged first on the HTTP responses it serves. `bdp-crosscheck` is the primary instrument: it validates a running scope's responses (this repo's or anyone else's) against the spec's generated JSON Schema, sharing no wire code with the thing it measures. `bdp-conformance` is the shared suite and runner; it can drive a subject over the protocol (the wire) or directly through the `BdpScope` trait — the excellent *local* normalization behind that wire. Because the HTTP binding is just the trait served, the two agree by construction. Lead with the wire; use the trait to normalize.

## Status

**`0.2.3-rc1`.** The core wire is frozen for this release candidate while the model settles; the CLI and HTTP front ends track it. This is a reference implementation of a specification still converging on 0.2 — expect the surface to move, and read `bdp scope` rather than assuming what a deployment supports.

## License

[MIT](LICENSE).
