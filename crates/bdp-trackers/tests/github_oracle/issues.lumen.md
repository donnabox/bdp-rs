> Historical test oracle only. This mapping is not an installed provider or an active protocol declaration.

# GitHub Issues — the `rust:github` head surface, AS BUILT

Induced-style oracle for a BDP head over the **GitHub REST Issues API** (version
`2022-11-28`, the `/repos/{owner}/{repo}/issues…` cluster). Names are the **contract's own**
(the REST schema's field names and the endpoints' own verbs), never our internal pack names.
This models **only the protocol surface**; it says nothing about how the head caches or stores.

**Status: INITIAL.** The core issue surface only — the hello-world slice plus CRUD, comments
and labels. §4 lists what is deferred and what to verify against the live API. This is the
hand-authored comparison oracle; the full surface is induced mechanically from GitHub's
published OpenAPI (`github/rest-api-description`) with `openapi-to-lumen.py` and cross-checked
against this file.

Declarations in the ` ```lumen! ` fences are current **Lumen 0.2.3**. The scope is one
repository: `rust:github:<owner>/<repo>`. Each callable is a `fn` in the `github` namespace
(BDP op path `github/<operationId>`); its HTTP binding is in a `/// http` metadata block.

## Headline shape

- **The addressable id is the per-repo `number`** (`1`, `2`, …), not the global database `id`
  or the GraphQL `node_id`. The BDP resource id within the repo-scope is `number`; `id` and
  `node_id` are carried as members, never as the anchor.
- **`body` is Markdown text**, an opaque string — not a structured document.
- **Closing is not deletion.** The REST Issues API has no hard delete; an issue leaves the open
  set by `state: "closed"`. A BDP `delete` on this head MUST lower to a close (state=closed),
  and is therefore reversible (`reopen`), unlike a core `delete`.
- **No optimistic-concurrency token.** The issue resource exposes no revision/version/etag, so
  guarded writes (`ifRevision`, `precondition`) are **not expressible** on this head — every
  write is last-write-wins. This is the headline gap against core's write model.
- **The list endpoint also returns pull requests.** Every PR is an issue on this API; an element
  carrying a `pull_request` member is a PR, not a plain issue. A head MUST surface or filter
  this; it is not an error in the data.
- **Pagination is `Link`-header relative** (`per_page`/`page` plus `rel="next"`), never a total
  count or an offset cursor in the body.

## §1. Representations

```lumen!
/// description: A GitHub login (the `login` field), e.g. `octocat`. The caller-facing handle for a user or org actor. Not stable across renames; the stable identity is `id`/`node_id`.
type Login is string

/// description: ISO 8601 / RFC 3339 timestamp in UTC, e.g. `2026-12-08T17:04:05Z`, exactly as the API emits it.
type Timestamp is string

/// description: A GitHub actor — the author/assignee of an issue or comment.
/// normative: `login` is the mutable handle; `id` (database) and `node_id` (GraphQL global id) are the stable identities. A head reads these; it never authenticates as this actor.
type User = {
  login:       Login,
  id:          int64,
  node_id:     string,
  type:        string,
  html_url?:   string,
  avatar_url?: string,
}

/// description: A repository label. `color` is a 6-hex-digit string with NO leading `#`.
type Label = {
  id:           int64,
  node_id:      string,
  name:         string,
  color:        string,
  description?: string,
  default:      bool,
}

/// description: A milestone the issue belongs to. `number` is per-repo, like an issue's.
type Milestone = {
  number:      int32,
  id:          int64,
  node_id:     string,
  title:       string,
  description?: string,
  /// description: `open` or `closed`. OPEN vocabulary as far as this head trusts it, but the API only emits these two.
  state:       string,
  open_issues: int32,
  closed_issues: int32,
  created_at:  Timestamp,
  updated_at:  Timestamp,
  due_on?:     Timestamp,
  closed_at?:  Timestamp,
}

/// description: One comment on an issue's thread.
/// normative: `user` is the GitHub-authenticated author, unlike v0's caller-asserted author. `body` is Markdown text.
type IssueComment = {
  id:                 int64,
  node_id:            string,
  body:               string,
  user:               User,
  created_at:         Timestamp,
  updated_at:         Timestamp,
  html_url?:          string,
  author_association: string,
}

/// description: The central issue representation — ONE flat schema returned by list, detail and create/update alike.
/// normative: The anchor is `number` (per-repo). An element carrying `pull_request` is a pull request surfaced through the issues API, not a plain issue. `state` is `open`|`closed`; `state_reason` refines a close (`completed`|`not_planned`|`reopened`|null). `comments` is a COUNT, not the thread. `labels` and `assignees` are the resolved sets, not edits.
type Issue = {
  number:              int32,
  id:                  int64,
  node_id:             string,
  html_url:            string,
  title:               string,
  body?:               string,
  /// description: `open` or `closed`.
  state:               string,
  /// description: Why a closed issue closed: `completed`, `not_planned`, `reopened`, or absent/null when open.
  state_reason?:       string,
  user:                User,
  assignee?:           User,
  assignees:           User[],
  labels:              Label[],
  milestone?:          Milestone,
  comments:            int32,
  locked:              bool,
  active_lock_reason?: string,
  created_at:          Timestamp,
  updated_at:          Timestamp,
  closed_at?:          Timestamp,
  author_association:  string,
  /// description: Present ONLY when this row is a pull request. Its presence is the PR discriminator.
  pull_request?:       json,
}
```

## §2. Operations — read

```lumen!
/// http: GET /repos/{owner}/{repo}/issues
/// description: List issues in the repo-scope. Returns the flat `Issue` rows, PRs included (filter on `pull_request`). Pagination is Link-header relative via `per_page`/`page`.
/// bdp: list
fn listIssues(
  /// description: `open` (default), `closed`, or `all`.
  state?:     string,
  /// description: Comma-separated label names; AND-matched.
  labels?:    string,
  /// description: `created` | `updated` | `comments`.
  sort?:      string,
  /// description: `asc` | `desc`.
  direction?: string,
  /// description: Only issues updated at or after this time.
  since?:     Timestamp,
  milestone?: string,
  assignee?:  string,
  creator?:   string,
  per_page?:  int32,
  page?:      int32,
) -> Issue[]

/// http: GET /repos/{owner}/{repo}/issues/{issue_number}
/// description: Read one issue by its per-repo number.
/// bdp: get
fn getIssue(issue_number: int32) -> Issue
```

## §2. Operations — write

```lumen!
/// http: POST /repos/{owner}/{repo}/issues
/// description: Open a new issue. `title` is required; the number is minted by GitHub.
/// bdp: create (server-allocated id = the minted `number`)
fn createIssue(
  title:      string,
  body?:      string,
  assignees?: Login[],
  milestone?: int32,
  labels?:    string[],
) -> Issue

/// http: PATCH /repos/{owner}/{repo}/issues/{issue_number}
/// description: Update an issue. Every member is optional; presence is the signal. Setting `state` is how an issue is closed/reopened — there is no separate close verb.
/// normative: Last-write-wins; no precondition is expressible (see headline gap). `state_reason` only lands alongside `state: "closed"`.
/// bdp: patch (also carries close/reopen)
fn updateIssue(
  issue_number: int32,
  title?:       string,
  body?:        string,
  /// description: `open` | `closed`.
  state?:       string,
  state_reason?: string,
  assignees?:   Login[],
  milestone?:   int32,
  labels?:      string[],
) -> Issue

/// http: POST /repos/{owner}/{repo}/issues/{issue_number}/comments
/// description: Append one comment to an issue's thread.
/// bdp: call github/createComment
fn createComment(issue_number: int32, body: string) -> IssueComment

/// http: GET /repos/{owner}/{repo}/issues/{issue_number}/comments
/// bdp: call github/listComments
fn listComments(issue_number: int32, per_page?: int32, page?: int32) -> IssueComment[]

/// http: POST /repos/{owner}/{repo}/issues/{issue_number}/labels
/// description: ADD labels to the existing set (does not replace). PUT replaces, DELETE .../labels/{name} removes one.
/// bdp: call github/addLabels
fn addLabels(issue_number: int32, labels: string[]) -> Label[]

/// http: PUT /repos/{owner}/{repo}/issues/{issue_number}/lock
/// description: Lock the conversation. `lock_reason` is one of `off-topic`|`too heated`|`resolved`|`spam`. Unlock is DELETE on the same path.
/// bdp: call github/lockIssue
fn lockIssue(issue_number: int32, lock_reason?: string) -> unit
```

## §3. Faults

```lumen!
/// description: Shared error outcomes on this surface, as GitHub emits them.
/// normative: 401 unauthorized (bad/absent credentials), 403 forbidden (rate limit — read `Retry-After`/`X-RateLimit-*` — or insufficient scope), 404 not found (also masks "no read access"), 410 gone (issue on a deleted/transferred resource), 422 unprocessable (validation). The body is GitHub's `{message, errors?, documentation_url}`, NOT RFC 9457.
type GithubError = {
  message:           string,
  documentation_url?: string,
  errors?:           json,
}
```

## §4. Deferred / verify

Deferred from this initial pass (Shelly to add, or induce from GitHub's OpenAPI):
- **Assignees ops** (`POST`/`DELETE .../assignees`), **set/remove individual label**
  (`PUT`/`DELETE .../labels[/{name}]`), **list events / timeline**, **reactions**, **sub-issues**
  and the newer issue-type field.
- **Milestones** and **labels** as their own collections (`/repos/{owner}/{repo}/milestones`,
  `/labels`).
- **Search** (`GET /search/issues`) — a different endpoint, different pagination and ranking.

To verify against the live API before implementing:
- Exact `state_reason` enum and when each is accepted on `updateIssue`.
- `author_association` enum values.
- Whether `assignees` on create/update fully replaces or merges (it replaces).
- The `Link`-header pagination contract and the `X-RateLimit-*` headers the head must surface
  as fault detail.
- Official source of truth: GitHub REST docs for Issues and `github/rest-api-description`
  (the OpenAPI) at version `2022-11-28`.
