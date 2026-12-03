# bdp-fs

A filesystem-backed storage backend for the Beads Protocol (BDP) — one file per resource, current
state only.

## What it is

`bdp-fs` implements the workspace's `BdpScope` trait (from `bdp-primitives`) against a directory on
disk. Its storage model is deliberately the simplest one a BDP backend can have: each resource is
exactly one file holding its current full state, mapped 1:1 with its id. There is no invented
revision log and no minted revision tokens — history belongs to git. Open a scope with
`FsScope::open(root, scope)`.

## Key design points

- **One file per resource, 1:1 with its id.** Each resource lives at a single path under the scope
  directory and holds its current state. A write replaces that file via temp-then-rename (atomic
  per file).
- **Git owns history.** The store root is a git repository, each `apply` is committed as one git
  commit (one transaction = one commit), and the `changes` changefeed reads history straight back
  out of `git log` — a create/update carries the file's content at that commit, a delete carries
  top-level provenance.
- **Unversioned and reusable.** The store mints no revisions, so write refs are unpinned and
  revision-dependent behaviour relaxes scope-wide (`revisionModel: Unversioned`). Because a
  tombstone is itself a revision, the scope keeps none: a `delete` unlinks the file and frees the
  id (`idModel: Reusable`), so a later read is `NotFound` (404, never 410) and a re-create at the
  same id succeeds. Both limitations are advertised in `capabilities()` rather than left implicit,
  including `if_match: false` on every write guard.
- **Atomic write-sets.** An `apply` validates every write against an in-memory snapshot before
  touching disk, so a set that fails validation leaves the store untouched, and the whole set lands
  as one git commit.
- **Markdown projection.** With projection on (the default), `.md` files with YAML-subset front
  matter are read as resources — front matter maps to the body, prose maps to `body.body` — and
  writes to a markdown-backed record stay markdown. A `.json` file wins over a `.md` of the same id.
- **Derived edge index.** Ref-properties and relationship resources are projected into an in-memory
  edge index on every write (for traversal and constraint checks); refs are bare `ResourceId`
  values, and deleting a structural endpoint cascades to the relationship bound to it.

## Role in the workspace

One of several interchangeable `BdpScope` backends. Where the event-sourced backends keep a full
revision history, `bdp-fs` is the plain-files option: human-readable on disk, unversioned, and
leaning on git for history.

## Supported primitives

`get`, `resolve`, `list`, `create`, `put`, `patch`, `delete`, `apply`, `changes`, and
`export`/`import` (current state only). `revisions` is never offered — it belongs only to a
versioned scope — and `pull`/`evaluate`/`call`/`push`/`cancel` keep the trait's not-implemented
default.
