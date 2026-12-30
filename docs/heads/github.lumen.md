# GitHub repository · issues and pull requests

A connection fixes the repository owner and name. GitHub allocates one
number sequence for issues and pull requests in that repository. That
number becomes `issue/<number>` for issues and `pr/<number>` for pull
requests. A bare number or the wrong prefix returns 404 on a resource GET. The numeric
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
  fn showIssue(number: integer) -> Issue
  fn listIssues(state?: string, limit?: integer, label?: string, assignee?: string) -> IssuePage
  fn listPullRequests(state?: string, limit?: integer, label?: string, assignee?: string) -> PullRequestPage
  fn getPullRequest(number: integer) -> PullRequestDetail

  type PullRequestPage = { items: [{ id: { id: string }, type: string, body: PullRequest }] }
  type PullRequestDetail = {
    number: integer,
    title: string,
    state: string,
    merged: bool,
    head: { ref: string, sha: string },
    base: { ref: string, sha: string },
  }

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

## Try the read-only repository provider

Build both binaries from the repository root. An explicit owner and repository
select the repository. The service binds only to loopback and requests
public GitHub data without credentials.

```sh
cargo build --locked -p bdp-cli
cargo build --locked -p bdp-trackers --example tracker
target/debug/examples/tracker github gastownhall/bdp 47352
```

In another terminal in this checkout, define a helper for this endpoint.
It leaves your default connection alone.

```sh
repo_bdp() { target/debug/bdp --remote http://127.0.0.1:47352 "$@"; }
repo_bdp github --help
repo_bdp github issue list --state open --limit 5
repo_bdp github issue show 997
repo_bdp github pr list --state closed --limit 5
repo_bdp github pr show 1002 --json
repo_bdp show issue/997
repo_bdp show pr/1002 --output-format markdown
repo_bdp show pr/1002 --output-format json
repo_bdp list --output-format jsonl
```

The two lists accept `--state open|closed|all` (default `all`), `--label`,
`--assignee` and `--limit` (default 50, zero for all). They filter each page
of the shared repository inventory before applying the limit. A failed page
fails the request. Large scans can exhaust GitHub's anonymous rate limit.

`github pr show` reads native details from the repository's pulls endpoint,
including head and base refs, draft and merge information when present.
A fork head is allowed. The base repository and number must match.
`github issue show` only accepts an issue number. The existing
`github get-issue` reads either kind through the issues endpoint.

## List and count

For both types, `titleProperty` selects `title` and `bodyProperty` selects
`body`. A resource GET without Accept returns Markdown with the remaining
fields in front matter. A null description stays in front matter.
Use `curl -H 'Accept:' http://127.0.0.1:47352/pr/1002` to omit curl's
default wildcard. Explicit `*/*` and `application/json` return JSON.
The CLI defaults to `--output-format markdown`, which requests Markdown for
show and discovery and prints tables for lists. Use `json` for one JSON
document or `jsonl` for one JSON value per line in a collection.
An explicit mode sets only `Accept` on GET. Calls also carry
`metadata.outputMode`. Omitting the flag leaves this key absent.
Markdown is available for GET. Use JSON for GitHub commands returning
page objects. Core list returns an array and also supports JSONL.
Internal command discovery requests JSON.

`bdp show issue/997` or `bdp show pr/1002` returns the typed summary. Core list and
Stdlib query, search and count include both kinds and visible system
resources. To count only PRs, use an exact type predicate.

```sh
repo_bdp count --where '{"kind":"cond","condition":{"kind":"is-type","type":{"type":"github/pull-request"},"match":"exact"}}'
```

Issue sync is a separate, restricted writer. It excludes pull requests from
sync and refuses to update them. Run `python3 scripts/check-github-repository.py`
for a local replay without credentials or live traffic.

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

Issue workflow commands exclude pull requests. Ready and blocked select open issues.
Readiness uses GitHub's open blocker count. `state ID` also accepts
`stateReason`. Comments are issue comments, excluding review threads.
Dependencies and children are restricted to this repository.
