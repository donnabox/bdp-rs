# `bdp-rs`: BDP Reference Implementation

This repository contains reference implementations of the [**Beads Protocol (BDP)**](https://github.com/gastownhall/bdp). It is **not** a normative part of the BDP specification; it exists to exercise and validate the protocol and to give BDP implementors and users a reference to work from.

Any discrepancies between the BDP spec and this repo are defects that need to be addressed. For maximum visibility, please file issues in the [BDP spec repo](https://github.com/gastownhall/bdp), even if you are certain the reference implementation is the one that's wrong. Because these are clean-room implementations built purely from the spec, **bdp-rs conformance bugs are inherently issues that the spec needs to address**.

The reference implementation is organized around a single Rust trait, **`BdpScope`**, which is the conformance boundary: every storage backend implements it, and the two front ends — a command-line client and an HTTP service — are thin facades over it. A local read and a remote read of the same resource return the same answer, because both run the same trait. That isomorphism — the trait and the HTTP wire being two faces of one surface — is the spine of the whole repo.

[Try Memory and Issue on RC7](docs/common-packages.md) · [Run a BDP scope over private pipes or Unix sockets](docs/stdio.md)

## What's in this repo?

- **Storage backends** — independent implementations of BDP's resource model. Three track the current spec: PostgreSQL, filesystem, and in-memory; a Dolt backend and a TerminusDB spike sit alongside them.
- **An HTTP service and client** — a server that exposes any backend over the BDP HTTP protocol, and a matching client that speaks it.
- **The `bdp` CLI** — one command-line tool to drive all of it, against a local backend or a remote service.
- **Conformance & cross-check tooling** — to hold any implementation, this one or anyone else's, to the spec.

## BDP-RS Architecture

The **`BdpScope`** trait, in the [`bdp-primitives`](crates/bdp-primitives) crate, is an in-memory abstraction for BDP that every implementation in this repo is built on. It is designed to be isomorphic with [BDP's core model](https://github.com/gastownhall/bdp): one place to test and wire everything, independent of the transport.

The translation of that trait to and from the BDP HTTP protocol lives in the [`bdp-protocol`](crates/bdp-protocol) crate — it serves any `impl BdpScope` as an HTTP service, and its client speaks to any service as if it were the trait again. Because both ends run the same trait, a local read and a remote read of the same resource return the same answer.

Use `bdp -R TARGET` or `bdp --remote TARGET` for one command. An explicit target takes precedence over `BDP_REMOTE`. Run `bdp scope` to inspect the selected service.

- **a personal remote** — register it offline with `bdp remote add work https://bdp.example.com`, then use `bdp -R work scope`

- **a service over HTTP** — `--remote http(s)://host[/prefix]`, or remembered with `bdp connect`
- **a local backend**, driven in-process — `--remote rust:<backend>`: `rust:fs:<path>` · [`rust:git:<repo>`](docs/heads/git.lumen.md) · `rust:pg[:<conn>]` · `rust:inmem:`

Output defaults to text. Use `bdp --output-format json reflect` for full member
beads or `bdp reflect --member-type type --output-format raw` for compact type schemas.
The [Linear](docs/heads/linear.lumen.md) and [GitHub](docs/heads/github.lumen.md)
packages declare the tracker types and lookups. Run `python3 scripts/tracker-members.py`
with `lumen` on PATH to regenerate their embedded declarations, or add `--check` to verify them.

Run `bdp --help` for local client help. With an HTTP scope, run `bdp` to
list live commands and types or `bdp reflected --help` to browse the command tree.
Use `bdp <command> --help` for a projected command's flags. Projected commands print the operation result. For example,
`bdp show ID` returns `found` and `missing` arrays. Use `bdp call` for the full reply envelope
or `bdp core show ID` to read a single resource directly. In-process stores keep their
direct primitive commands. See [backend URLs](crates/bdp-cli/README.md).

```bash
cargo build -p bdp-cli && alias bdp=./target/debug/bdp

# talk to a service, and remember it as the default
bdp connect http://127.0.0.1:8787
bdp --help
bdp reflect
bdp count
bdp list
bdp list --remote https://bdp.example.com          # override for one command

# drive a local store directly, in-process — no service needed
bdp --remote rust:fs:/tmp/bdp create --type issue/task --body '{"title":"first"}'
bdp --remote rust:inmem: list
```

`bdp serve` starts with a fresh in-memory backend unless you choose one with `--store`. It ignores saved client connections and `BDP_REMOTE`. Use `--bind` for the listening address and `--base-url` for the public URL advertised in links when it differs from the listening address.

```bash
bdp serve --store rust:inmem:      --bind 127.0.0.1:8787
bdp serve --store rust:fs:/tmp/bdp --bind 127.0.0.1:8787
bdp serve --store rust:pg          --bind 127.0.0.1:8787 --base-url https://bdp.example.com
```

When installed Core List offers sorting, both commands below order by
`body.title` descending and then by `id.id` ascending. Repeated `--sort` flags
append keys in order. Quote each JSON key as one CSV field and double its
internal quotes. JSON field arrays start at the resource envelope.

```sh
bdp list --sort 'title:desc,"{""field"":[""id"",""id""],""direction"":""asc""}"'
bdp core list --sort title:desc --sort '"{""field"":[""id"",""id""],""direction"":""asc""}"'
```

## Crates

**Core**

| crate | what it is |
|-------|------------|
| `bdp-primitives` | the runtime-native `BdpScope` trait and types — the conformance boundary |
| `bdp-jsonpatch` | the shared RFC 6902 (JSON Patch) applier used by `update` |

**Storage backends** — each implements `BdpScope`

Postgres and the in-memory store are **event-sourced**: an append-only revision log is the source of truth, current state and projections are materialized from it, a write is an atomic log-append, and the changefeed *is* that log. The versioned SQL/graph backends (Dolt, TerminusDB) take their history from their own native versioning — a commit DAG, a content-addressed layer chain — rather than a BDP revision log. The filesystem store keeps only current state. What a deployment actually supports — pinned refs, revision history, retirement semantics — it advertises through **capabilities**, which clients read rather than assume (`bdp scope`).

| crate | store | versioning | status |
|-------|-------|------------|--------|
| `bdp-postgres` | PostgreSQL, event-sourced | versioned · permanent ids | primary backend |
| `bdp-fs` | filesystem, one file per resource | unversioned · current state (history left to git) | secondary |
| `bdp-inmem` | in-memory, event-sourced semantics | versioned · ephemeral | reference / tests |
| `bdp-dolt` | Dolt — git-for-data, a versioned SQL database | versioned | research |
| `bdp-terminus` | TerminusDB layered triple store | versioned | feasibility spike (get/put) |

[bdp-trackers](crates/bdp-trackers/README.md) serves read-only GitHub Issues and Linear scopes with reflected issue operations.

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

## Conformance

**The wire is what's normative** — a BDP implementation is judged first on the HTTP responses it serves. `bdp-crosscheck` is the primary instrument: it validates a running scope's responses (this repo's or anyone else's) against the spec's generated JSON Schema, sharing no wire code with the thing it measures. `bdp-conformance` is the shared suite and runner; it can drive a subject over the protocol (the wire) or directly through the `BdpScope` trait — the excellent *local* normalization behind that wire. Because the HTTP binding is just the trait served, the two agree by construction. Lead with the wire; use the trait to normalize.

## Status

**`0.2.3-rc1`.** The core wire is frozen for this release candidate while the model settles; the CLI and HTTP front ends track it. This is a reference implementation of a specification still converging on 0.2 — expect the surface to move, and read `bdp scope` rather than assuming what a deployment supports.

## License

[MIT](LICENSE).

### Scope output on current HTTP services

`bdp scope` verifies the service descriptor and direct capabilities under
the saved mount. A terminal displays two labeled sections. A pipe defaults
to the JSON pair. Use `bdp scope --output-format json` for machine input.

For explicit Markdown redirected to a file or pipe, the CLI writes the
original root response immediately followed by the original capabilities
response, after validating both. It adds no separator or newline. The root
description may contain delimiters or end without a newline, so the boundary
cannot reliably be recovered from the output. This provisional CLI convention
does not define a protocol framing format.
