# bdp-dolt

A Dolt-backed storage backend for the Beads Protocol (BDP), built on Dolt's native versioning.

## What it is

`bdp-dolt` implements the workspace's `BdpScope` trait (from `bdp-primitives`) on top of
[Dolt](https://github.com/dolthub/dolt) — "git for data": a MySQL-compatible SQL database with
native git-like versioning (commits, branches, diffs, and merges on the data itself). One Dolt
repository serves one scope; open it with `DoltScope::open(dir, scope_name)`.

The question this backend answers is whether a store's own versioning can carry the BDP revision
model *and* the changefeed, rather than a hand-rolled append-only log. With Dolt the answer is yes,
and provenance (committer, date, message) rides along for free from `dolt_log`.

## Key design points

- **One mutable table; the commit DAG is the history.** The current state lives in a single `beads`
  table (plain upsert/delete). There is no append-only revision log — Dolt's own commit DAG is the
  revision history.
- **A revision is a Dolt commit hash.** Each `apply` produces exactly one commit, shared by every
  resource written in that write-set. Pinned-revision reads and time-travel are native
  (`SELECT ... FROM beads AS OF '<commit>'`).
- **Atomic write-sets.** A write-set stages its mutations and re-derived edges into Dolt's working
  set in one transaction, runs the acyclicity check over the staged edges, then seals it as one
  commit — all-or-nothing, with one commit per changefeed transaction.
- **Changefeed for free.** The changefeed is derived from native history: `dolt_diff_beads`
  (added/modified/removed → Create/Update/Delete) joined to `dolt_log` for ordinals and provenance,
  with the post-image riding inline in the diff.
- **Erased vs NotFound recovered from history.** The current table loses a row on delete, but the
  distinction between a retired resource (`Erased`) and one that never existed (`NotFound`) is
  recovered from the id's newest diff in native history.
- **Edges projection and traversal.** An `edges` table materializes every ref-property; it is
  re-derived inside each commit and backs both the acyclicity check and a `walk` traversal
  (forward/reverse, bounded or full transitive closure).

## Driver and limitations

The backend shells out to the `dolt` CLI (`dolt sql`), giving a dependency-free, offline build that
exercises Dolt's native versioning verbs directly; writes serialize behind a write-mutex. This is a
per-operation process spawn with a single writer. The production path is `dolt sql-server` plus a
MySQL driver running the identical SQL — the versioning model is unchanged, and nothing in the
advertised behavior depends on the CLI shape.
