# bdp-cleanroom

A clean-room prototype (from the sealed BDP spec, **not** the beads/dolt code) of the BDP
storage/state model and query execution. It exists to prove, before the project commits:
**(a)** the storage/state model is sound, and **(b)** the query language can perform — at scale,
with real transactional guarantees. Shelly's charter; keyed off `agent-memory/bdp/nolinks/`.

The store is **event-sourced**: the append-only revision log is the source of truth, the graph
(the `edges` projection) is materialized from it, a transaction is an atomic log-append +
projection update, and the changefeed *is* the log.

## Crates
- **`bdp-primitives`** — the runtime-native `BdpScope` trait + types. The conformance boundary;
  both backends implement it. `get` is the only mandatory primitive; the rest are à la carte.
- **`bdp-postgres`** — the postgres store (**leads**). Append-log + derived `edges`, `apply` as
  the atomic transaction, acyclicity reachability check on write. Schema in `migrations/`.
- **`bdp-fs`** — a filesystem store, built in parallel against the same trait.

## Status
Scaffold + schema + skeletons. Postgres read/write path, eval (LumenAst → SQL hybrid), and the
benchmarks (uniqueness via edge indexes; acyclicity via reachability-on-write) are next.

Facade: a CLI to drive tests — no HTTP head until the v0.2 spec feels good.
