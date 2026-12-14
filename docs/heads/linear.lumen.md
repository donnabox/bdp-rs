# Linear · one team

A Linear connection selects one team. The service resolves its name or key
to a team UUID once, then uses that UUID for every page and checks it again
on every lookup. An issue from another team looks missing.

## Issue

`linear/Issue` is the BeadType. Its instances have type `linear/issue`. The
resource id is the immutable issue UUID. Use the shorter `identifier` for
display and for interactive lookups. If an issue moves, the identifier
can change. The body keeps Linear's field names, including the distinction
between an unassigned issue and an assignee with a name.

```lumen!
module linear {
  type Issue = {
    id: string,
    identifier: string,
    title: string,
    description: string | null,
    url: string,
    createdAt: string,
    updatedAt: string,
    priority: number,
    labels: [{ name: string }],
    hasActiveBlocker: bool,
    snoozedUntilAt: string | null,
    state: { name: string, type: string },
    assignee: { name: string } | null,
    team: { id: string },
  }

  fn issue(id: string) -> Issue

  fn status() -> StatusSummary
  fn state(id: string, dimension?: string) -> string | number | null
  fn ready(limit?: integer, label?: string, assignee?: string) -> IssuePage
  fn readyCount(label?: string, assignee?: string) -> integer
  fn blocked(limit?: integer, label?: string, assignee?: string) -> IssuePage
  fn search(text: string, limit?: integer, label?: string, assignee?: string) -> IssuePage
  fn stale(days?: integer, limit?: integer, label?: string, assignee?: string) -> IssuePage
  fn findDuplicates() -> [DuplicateGroup]
  fn labelList(id: string) -> [string]
  fn labelListAll() -> [LabelCount]
  fn comments(id: string) -> [Comment]
  fn children(parent: string) -> [Issue]
  fn depList(id: string, direction?: string) -> [Dependency]
  fn depCount(id: string, direction?: string) -> integer
  fn depTree(id: string, direction?: string, depth?: integer) -> [Dependency]

  type IssuePage = { items: [{ id: { id: string }, type: string, body: Issue }] }
  type StatusSummary = { total: integer, byStatus: any, ready: integer, blocked: integer }
  type DuplicateGroup = { title: string, ids: [string] }
  type LabelCount = { label: string, count: integer }
  type Comment = { id: string, body: string, createdAt: string }
  type Dependency = { from: string, to: string, title: string, depth: integer }
}
```

## issue

`bdp issue BDP-1` calls the Operation at `sys/packages/linear/issue`.
The single positional argument is Linear's GraphQL `issue(id: ...)` input,
either a UUID or an identifier. The result is the selected issue body.
Use `bdp show BDP-1` for the BDP resource envelope and missing-reference list.

## List and count

The service reads `team(id: ...).issues(first: ..., after: ...)` in pages of
at most 50. It follows `pageInfo.endCursor` while `hasNextPage` is true.
The binding composes `stdlib/list` and `stdlib/count` over these pages.
`bdp count --group-by state.name` groups by workflow state. A list limit
bounds the returned page, while the binding can still scan the whole team.

## Issue operations

The provider implements the read-only subset of the issue and stdlib commands
in asdesired. Reflected members live in this provider's own package.
Use `bdp status` for counts by workflow state. `bdp state ID` prints the
current state. Its optional second argument selects a dimension such as
`assignee` or `title`. The issue id is local to this connection.

- `ready`, `ready-count` and `blocked` use tracker dependencies. Ready
  means eligible under the rules below, with no active blockers.
- `search TEXT` matches a title substring or an id prefix, ignoring case.
  `stale --days 30` compares the last update with elapsed 24-hour days.
  Search, stale, ready and blocked return an issue page. Use `-n` or
  `--limit` (100 for ready, 50 otherwise, 0 for unlimited). Filter by
  `--assignee` or `--label` on these commands and ready-count.
- `find-duplicates` groups identical titles after folding case and whitespace.
  It suggests candidates only.
- `label list ID` and `label list-all` show labels and issue counts.
- `comments ID` reads the discussion. `children ID` reads direct sub-issues.
- `dep list ID`, `dep count ID` and `dep tree ID` follow explicit blocking
  relationships. Direction defaults to `down` (blockers). Use `--direction up`
  for dependents or `both` for both. Tree traversal defaults to three levels
  and visits each issue once. Edges point from the dependent to the blocker.

These endpoints cannot modify tracker data. A missing source capability
is omitted from discovery. Collection reads follow the provider's cursors.

Collection commands scan the connected team. Ready work is unsnoozed
and in an unstarted state. Blocked work includes active issues with
unresolved blockers, even when work has started. A blocker in another team
can prevent readiness, but its details never appear. `state ID priority`
returns the native Linear priority. Stale excludes completed and canceled work.
