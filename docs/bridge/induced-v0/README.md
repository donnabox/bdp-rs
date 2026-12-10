# Induced Lumen set — the v0 surface as built

> **Snapshot, hand-written.** Copied on 2026-12-06 from the bdp worktree where it was drafted on 2026-12-05.
> It is the comparison oracle for the generated OpenAPI → Lumen output ([../06-openapi-to-lumen-brief.md](../06-openapi-to-lumen-brief.md)).
> Known gaps against `openapi.v0.yaml` at `c9d5848a9`: it lacks `advanceMolecule`, `batchGetIssues`, `heartbeatIssue`,
> `listBlockedIssues` and `reclaimIssues`, and it renames the four memory operations. Do not hand-edit it to match.


These files describe the beads **v0 HTTP surface exactly as it exists today**, induced from the
v0 OpenAPI (`internal/httpapi/spec/openapi.v0.yaml`, the doc the beads Go server is generated
against). They are the *as-built* baseline for the induced → enhanced → idealized method
(described in the bdp repo at `docs/v0-bridge/README.md`, not copied here).

- They model **only the protocol surface** — routes, envelopes, parameters, status codes. They
  do not describe how any backend stores data.
- They are deliberately *behind* the idealized packs in
  [`specs/src/packs`](https://github.com/gastownhall/bdp/tree/main/specs/src/packs): the gap between an induced file and its
  idealized sibling is what the cross-impact table's rows close.

## The naming hierarchy

The v0 contract has **no OpenAPI `tags`**. Its only grouping is the **URL path** under
`/v0/beads/`: the first path segment after that prefix is the area. So the induced files are
named for the contract's own areas (plural, as the paths spell them), **not** for our internal
pack names:

| induced file | contract paths | operations |
|---|---|---|
| `memories.lumen` | `/v0/beads/memories`, `/memories/{key}` | listMemories, rememberMemory, getMemory, forgetMemory |
| `issues.lumen` | `/v0/beads/issues…` (+ `/{id}`, lifecycle, batch) | listIssues, createIssue, queryIssues, countIssues, getIssue, updateIssue, listRelatedIssues, addComment, claimIssue, releaseIssue, closeIssue, reopenIssue, compareAndSetMetadata, sweepIssues, deleteIssues, batchCreateIssues, applyBatch, batchCloseIssues, claimNextIssue |
| `dependencies.lumen` | `/v0/beads/dependencies…`, `/dependencies/{cycles,tree,blocking}` | listDependencies, countDependencyEdges, listBlockingAnnotations, addDependencies, removeDependency, listDependencyCycles, getDependencyTree |
| `config.lumen` | `/v0/beads/config`, `/config/{key}` | listSettings, getSetting, setSetting, unsetSetting |
| `events.lumen` | `/v0/beads/events`, `/events:watch` | listEvents, watchEvents |
| `system.lumen` | `/v0/beads/{health,context,ready,ready:count,stats}` | health, getContext, listReadyWork, countReadyWork, getStats |

`system.lumen` holds the **top-level operations** — the ones mounted directly under
`/v0/beads/` with no collection noun. They are not a resource area; the contract just puts them
at the root.

## Where our pack names went

Our idealized `specs/src/packs` are organized by *our* cross-cutting concepts (`issue`,
`memory`, `stdlib`, `ops`). Two of those have **no counterpart area in v0** — they are our
inventions — so their members are scattered across the contract's areas as-built:

| our pack op | lives in v0 as | induced file |
|---|---|---|
| `ops.health` | `health` (top-level) | `system.lumen` |
| `ops.getConfig` / `ops.listConfig` | `getSetting` / `listSettings` | `config.lumen` |
| `stdlib.getContext` *(idealized)* | `getContext` (top-level) | `system.lumen` |
| `stdlib.getStats` *(idealized)* | `getStats` (top-level) | `system.lumen` |
| `stdlib.listReadyWork` / `countReadyWork` *(idealized)* | `listReadyWork` / `countReadyWork` (top-level) | `system.lumen` |
| `stdlib.query` / `count` / `getMany` *(idealized generics)* | concrete instances: `queryIssues`, `countIssues`/`countDependencyEdges`/`countReadyWork`, `listIssues`/`getIssue` | `issues.lumen`, `dependencies.lumen`, `system.lumen` |
| `stdlib.graph` *(idealized generic)* | `getDependencyTree`, `listDependencyCycles` | `dependencies.lumen` |

The takeaway: `stdlib` and `ops` are **not v0 areas**. As-built, there is no generic read
primitive and no generic op dispatcher — there are concrete, per-area operations. Making those
generic (the `call` tunnel, selector/filter projection) is precisely what the *enhanced* set
adds; see the cross-impact table rows 1–2.

**Status:** `memories` worked as the shape exemplar; `issues`/`dependencies`/`config`/`events`/
`system` induced from the OpenAPI alongside it.
