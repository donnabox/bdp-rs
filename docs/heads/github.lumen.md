# GitHub Issues · one repository

A connection fixes the repository owner and name. GitHub allocates one
number sequence for issues and pull requests in that repository. That
number, rendered as a decimal string, is the BDP resource id. The numeric
`id` inside the body is GitHub's database id and serves a different purpose.

## Issue and PullRequest

The Issues REST endpoint returns both shapes. The presence of
`pull_request` selects the `github/PullRequest` BeadType, otherwise the row
is a `github/Issue`. Their instance paths are `github/pull-request` and
`github/issue`. Both records are open. The fields below are the shared
reading surface and the adapter preserves additional REST properties.

```lumen!
module github {
  type Issue = {
    id: integer,
    number: integer,
    title: string,
    state: string,
    body: string | null,
    html_url: string,
    created_at: string,
    updated_at: string,
  }

  type PullRequest = {
    id: integer,
    number: integer,
    title: string,
    state: string,
    body: string | null,
    html_url: string,
    created_at: string,
    updated_at: string,
    pull_request: { url: string },
  }

  fn getIssue(issue_number: integer) -> Issue | PullRequest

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

## getIssue

`bdp get-issue 885` invokes `sys/packages/github/getIssue` with a positive
integer. It reads `GET /repos/{owner}/{repo}/issues/{issue_number}` and
returns the REST body. A closed issue is still readable by number.
`bdp show 885` returns the same body inside a BDP resource.

## List and count

`GET /repos/{owner}/{repo}/issues` lists open rows. The adapter follows
the next page in the Link header. The binding composes `stdlib/list` and
`stdlib/count` over these rows. Counts include open pull requests.
A list limit bounds the output page and can still require several requests.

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

Issue collection commands scan open issues only, excluding pull requests.
Readiness uses GitHub's open blocker count. `state ID` also accepts
`stateReason`. Comments are issue comments, excluding review threads.
Dependencies and children are restricted to this repository.
