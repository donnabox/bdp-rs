# bdp-inmem

An in-memory storage backend for the Beads Protocol (BDP) — the event-sourced semantics of the
postgres store, mirrored entirely in RAM.

## What it is

`bdp-inmem` implements the workspace's `BdpScope` trait (from `bdp-primitives`) with no external
dependencies: everything lives in process memory, so tests are instant and nothing is ever written
to disk. It mirrors the postgres backend's event-sourced semantics — an append-only revision log is
the source of truth, indexed per resource. Construct one with `InMemScope::new(scope_name)` (or
`InMemScope::default()` for a scope named `"inmem"`).

## Key design points

- **Append-only log is the source of truth.** A global revision log (ordinal = position) is the
  authority; a per-id index maps each resource to its revision positions, so the head is the last
  one and a pinned-rev read scans an id's few revisions. The changefeed is the log tailed by a
  cursor.
- **Volatile and ephemeral.** The store is never durable — a restart loses everything — and it
  reports `Ephemeral` through its discovery accessor. Separate scopes are separate, isolated RAM
  stores.
- **Versioned and permanent (within a process).** Every change mints a revision and keeps the
  tombstone, so a retired id is never reused or revived: reads distinguish `NotFound` (404) from
  `Erased` (410), a tombstone stays reachable by pinning its revision, and pinned-rev `get` is
  time-travel over the full in-RAM history.
- **Atomic apply with O(touched) rollback.** `apply` takes one write guard for the whole set and
  mutates real state incrementally (so later writes see earlier ones); on any error it truncates
  the log and restores each touched index entry from an undo journal — all-or-nothing.
- **Graph layer.** Edges are derived from bare-`ResourceId` ref-properties and from each
  relationship resource's `source -> target` adjacency; family-scoped acyclicity is enforced on
  every write that re-derives edges, and `walk` traverses the projection forward or reverse, bounded
  or to full transitive closure.
- **Full read/write surface.** Beyond `get`/`resolve`/`create`/`put`/`patch`/`delete`/`apply`, it
  implements `list` (flat-filter discovery over the nine addressable envelope roots, current state
  only), `revisions`, `export`/`import`, and the `changes` changefeed.

## Role in the workspace

One of several interchangeable `BdpScope` backends. It is the dependency-free, in-memory option:
useful as a fast test substrate and as a seed for a cache or hybrid query layer, while matching the
event-sourced behaviour of the durable backends.
