# bdp-postgres

A PostgreSQL-backed storage backend for the Beads Protocol (BDP) — an event-sourced `BdpScope`.

## What it is

`bdp-postgres` implements the workspace's `BdpScope` trait (from `bdp-primitives`) on top of
PostgreSQL. It is event-sourced: an append-only revision log is the source of truth, and the
resource graph is a materialized projection kept in lockstep with it. Connect and bind a scope
with `PgScope::connect(conn, scope_name)`; embedded schema migrations run idempotently on connect,
so a bare database is brought up to date automatically.

## Key design points

- **Append-only log is the source of truth.** The `resources` table is an append-only revision log
  (one row per revision, ordered by a global `ordinal`). The current state of a resource is simply
  its latest revision.
- **Edges are a materialized projection.** The log and local adjacency change in one
  transaction. Installed Core recognizes relationship bodies. Native writes also derive
  top-level property edges. HTTP graph separately scans visible relationship documents.
  See the [RC7 storage plan](rc7-storage-plan.md) for coverage and proposed changes.
- **Versioned and permanent.** Deletion records a tombstone. Reads distinguish
  `NotFound` (404, never existed) from `Erased` (410, retired). Explicit revival retains
  prior history. A retired ID cannot be reassigned to an unrelated resource.
- **Graph constraints enforced on write.** Acyclicity is checked per write via an iterative,
  breadth-first reachability pass over the indexed `edges` projection (O(V+E), one indexed probe
  per level), and uniqueness clashes surface as a conflict. A `walk` traversal (forward or reverse,
  bounded or full transitive closure) goes through the same traversal primitive.
- **Full read/write surface.** Beyond `get`/`create`/`put`/`patch`/`delete`/`apply`, the backend
  implements `list` (flat-filter discovery lowered to SQL over the nine addressable envelope roots),
  `revisions`, `export`/`import`, and a `changes` changefeed (the append-log tailed by a cursor).
- **The changefeed is the log.** Each committed change is one log row, resumable by cursor; a
  create/update carries its full post-image and a delete carries top-level provenance.

## Role in the workspace

One of several interchangeable `BdpScope` backends. Where Dolt and TerminusDB lean on a store's
native versioning, `bdp-postgres` builds the BDP revision model and changefeed explicitly on a
plain relational schema.

## Example

`examples/depgraph_plans.rs` seeds a dependency DAG through the real write path and captures
`EXPLAIN (ANALYZE, BUFFERS)` for the main dependency-graph query families, to confirm traversals
hit the intended `edges` indexes. It expects a live PostgreSQL instance.
