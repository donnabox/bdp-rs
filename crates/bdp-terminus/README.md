# bdp-terminus

A feasibility spike: a Beads Protocol (BDP) `BdpScope` on TerminusDB's embedded `terminus-store`.

## Status

This is a **feasibility spike, not a complete backend.** It implements the one mandatory primitive
(`get`) plus `put` and a `changes` changefeed, with a verified round-trip, to assess how well BDP
maps onto a layered immutable triple store. Everything else is left at the trait's `not_implemented`
default.

## What it is

`bdp-terminus` implements the workspace's `BdpScope` trait (from `bdp-primitives`) on top of
[`terminus-store`](https://crates.io/crates/terminus-store), TerminusDB's embedded, tokio-enabled
immutable *layered* triple store. Open (or create) a store with `TerminusScope::open(path)`. The
spike maps `Scope::This` onto a single named graph.

## Key design points

- **Beads become triples.** A bead with id `S` is stored as triples sharing subject `S`: its
  category, kind, type, `createdAt`, and lossless JSON blobs for properties and metadata. Each
  top-level ref-property becomes a real **node** edge to its referent, so references are native
  graph edges a WOQL/Datalog walk could traverse. The JSON blobs keep the round-trip lossless.
- **Revisions for free.** Each `put` commits a new immutable **layer** (a child of the current head)
  and moves the graph head to it. Layers are content-addressed by a `[u32; 5]` name, hex-encoded as
  the BDP `Rev`. A pinned-revision `get` resolves that exact layer and reads the bead's state as of
  it — native time-travel.
- **The changefeed is the layer chain.** `changes` walks `head -> parent -> ... -> base`, reverses
  into commit order, and turns each layer's per-commit delta into change events; the cursor is the
  layer name (the same value `put` returns as the minted revision).

## Findings

Revisions and time-travel map cleanly and essentially for free. The main gap found is provenance:
embedded `terminus-store` layers carry no commit timestamp, committer, or message, so that metadata
has no native home in this configuration and is left empty here.

## Role in the workspace

An interchangeable `BdpScope` backend used to ground a fit assessment for a layered immutable triple
store. It is not held to the full conformance surface that the complete backends are.
