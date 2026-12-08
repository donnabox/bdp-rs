# Jira Issues — the `rust:jira` head surface, AS BUILT

Induced-style oracle for a BDP head over the **Jira Cloud REST API v3** (the
`/rest/api/3/issue…` cluster). Names are the **contract's own** (the REST schema's field names
and the endpoints' own verbs), never our internal pack names. This models **only the protocol
surface**; it says nothing about how the head caches or stores.

**Status: INITIAL.** The core issue surface only — get/create/edit/delete, search, comments and
transitions. §4 lists what is deferred and what to verify against the live API. This is the
hand-authored comparison oracle; the full surface is induced mechanically from Atlassian's
published OpenAPI with `openapi-to-lumen.py` and cross-checked against this file.

Declarations in the ` ```lumen! ` fences are current **Lumen 0.2.3**. The scope is a Jira site,
optionally narrowed to a project: `rust:jira:<site>[/<project>]`. Each callable is a `fn` in the
`jira` namespace (BDP op path `jira/<operationId>`); its HTTP binding is in a `/// http`
metadata block.

## Headline shape

- **Two ids, both addressable: the numeric `id` and the human `key`** (`PROJ-123`). The BDP
  resource id is the `key`; `id` is carried as a member. A `key` can change when an issue moves
  project — so it is stable only within a project's lifetime, a caveat a head must surface.
- **`description` and comment `body` are ADF** (Atlassian Document Format) — a structured JSON
  document, NOT a plain string. This is the headline shape: the head either carries ADF opaquely
  (`json`) or renders to/from text at a declared boundary. This oracle carries it as `json`.
- **Status is transition-gated, not a field write.** You cannot set `status` by editing a field;
  it changes only by executing a workflow `transition`. So BDP cannot map a status change onto a
  `patch` — it is a `call jira/doTransition`. This is the headline divergence from the GitHub
  head, where state is a plain field.
- **Fields are a site-configured, dynamic vocabulary.** Beyond the system fields below, a site
  carries `customfield_*` of types it defines (`GET /rest/api/3/field` reflects them). Like v0's
  free-string `issue_type`, the field set is data, not a type this oracle fixes.
- **No optimistic-concurrency token.** The issue resource exposes no revision/version/etag the
  head can guard on, so `ifRevision`/`precondition` writes are **not expressible** — concurrent
  edits are last-write-wins. (Jira detects some conflicts server-side, but offers no token to
  compose a guard from.) This is the headline gap against core's write model.
- **Edit and transition return `204 No Content`,** not the updated issue; a head that wants the
  new state must read it back with `getIssue`.

## §1. Representations

```lumen!
/// description: The human-readable issue key, e.g. `PROJ-123`. The addressable anchor on this head. Stable within a project; can change if the issue moves project.
type IssueKey is string

/// description: ISO 8601 timestamp with offset, e.g. `2026-12-08T17:04:05.000+0000`, exactly as the API emits it.
type Timestamp is string

/// description: Atlassian Document Format — a structured rich-text document carried as opaque JSON. Comment bodies and issue descriptions are ADF, not strings.
/// normative: A client must not decode it as a string. The head either passes it through unchanged or renders at a declared text boundary; this oracle passes it through.
type Adf is json

/// description: A Jira actor, identified by `accountId` (GDPR-era; `username`/`key` are gone on Cloud).
type User = {
  accountId:    string,
  displayName:  string,
  emailAddress?: string,
  active:       bool,
}

/// description: An issue's type (`Bug`, `Task`, `Story`, `Epic`, `Sub-task`, …). A site-configured vocabulary; `id` is stable, `name` is the label.
type IssueType = {
  id:       string,
  name:     string,
  subtask:  bool,
}

/// description: A workflow status. `statusCategory` buckets it into `new` | `indeterminate` | `done` for tools that cannot know a site's custom statuses.
type Status = {
  id:             string,
  name:           string,
  statusCategory: {
    id:   int32,
    key:  string,
    name: string,
  },
}

/// description: The system fields of an issue. A real site also carries `customfield_*`; this oracle fixes only the system set.
/// normative: `status` is read-only here — it changes only through `doTransition`. `description` is ADF. `labels` are bare strings. Absent optional fields mean the field is unset or not on the issue's screen.
type IssueFields = {
  summary:        string,
  description?:   Adf,
  issuetype:      IssueType,
  project:        {
    id:   string,
    key:  string,
    name: string,
  },
  status:         Status,
  priority?:      {
    id:   string,
    name: string,
  },
  resolution?:    {
    id:   string,
    name: string,
  },
  assignee?:      User,
  reporter?:      User,
  creator?:       User,
  labels:         string[],
  created:        Timestamp,
  updated:        Timestamp,
  resolutiondate?: Timestamp,
  duedate?:       string,
  parent?:        json,
}

/// description: The central issue representation. `fields` holds the system fields above plus any `customfield_*` the site defines.
type Issue = {
  id:     string,
  key:    IssueKey,
  self:   string,
  fields: IssueFields,
}

/// description: One comment on an issue. `body` is ADF.
type Comment = {
  id:          string,
  author:      User,
  body:        Adf,
  created:     Timestamp,
  updated:     Timestamp,
  updateAuthor?: User,
}

/// description: One available workflow transition from the issue's current status. Execute it by `id`.
type Transition = {
  id:   string,
  name: string,
  to:   Status,
}
```

## §2. Operations — read

```lumen!
/// http: GET /rest/api/3/issue/{issueIdOrKey}
/// description: Read one issue by key or numeric id. `fields` narrows the returned field set; `expand` pulls in renderedFields/changelog/etc.
/// bdp: get
fn getIssue(issueIdOrKey: string, fields?: string, expand?: string) -> Issue

/// http: POST /rest/api/3/search/jql
/// description: Search by JQL. The enhanced search: token-paginated (`nextPageToken`), not offset. (The legacy offset `/rest/api/3/search` is deprecated — verify the current endpoint before implementing.)
/// bdp: list / query (the head's filter projection lowers to JQL)
fn searchIssues(jql: string, fields?: string[], maxResults?: int32, nextPageToken?: string) -> {
  issues:         Issue[],
  nextPageToken?: string,
  isLast:         bool,
}
```

## §2. Operations — write

```lumen!
/// http: POST /rest/api/3/issue
/// description: Create an issue. The required minimum is `project`, `issuetype` and `summary`, inside `fields`. Returns only ids, not the full issue.
/// bdp: create (server-allocated id = the minted `key`)
fn createIssue(fields: json) -> {
  id:   string,
  key:  IssueKey,
  self: string,
}

/// http: PUT /rest/api/3/issue/{issueIdOrKey}
/// description: Edit an issue. `fields` sets values directly; `update` applies verb-based edits (add/remove/set) for multi-valued fields. Returns 204 — read back for the new state.
/// normative: Cannot change `status` (use doTransition). Last-write-wins; no precondition expressible.
/// bdp: patch
fn editIssue(issueIdOrKey: string, fields?: json, update?: json) -> unit

/// http: DELETE /rest/api/3/issue/{issueIdOrKey}
/// description: Permanently delete an issue. `deleteSubtasks=true` is required if it has subtasks. This is a HARD delete, unlike the GitHub head's close-as-delete.
/// bdp: delete (needs force; irreversible)
fn deleteIssue(issueIdOrKey: string, deleteSubtasks?: bool) -> unit

/// http: GET /rest/api/3/issue/{issueIdOrKey}/comment
/// bdp: call jira/getComments
fn getComments(issueIdOrKey: string, startAt?: int32, maxResults?: int32) -> {
  comments:   Comment[],
  startAt:    int32,
  maxResults: int32,
  total:      int32,
}

/// http: POST /rest/api/3/issue/{issueIdOrKey}/comment
/// description: Add a comment. `body` is ADF.
/// bdp: call jira/addComment
fn addComment(issueIdOrKey: string, body: Adf) -> Comment

/// http: GET /rest/api/3/issue/{issueIdOrKey}/transitions
/// description: The transitions available from the issue's CURRENT status. The set is status- and workflow-dependent.
/// bdp: call jira/getTransitions
fn getTransitions(issueIdOrKey: string) -> { transitions: Transition[] }

/// http: POST /rest/api/3/issue/{issueIdOrKey}/transitions
/// description: Execute a transition by id — the ONLY way to change status. May require `fields` (e.g. a resolution) the transition screen mandates. Returns 204.
/// bdp: call jira/doTransition
fn doTransition(issueIdOrKey: string, transition: { id: string }, fields?: json) -> unit

/// http: PUT /rest/api/3/issue/{issueIdOrKey}/assignee
/// description: Assign the issue. `accountId: null` unassigns; the string `"-1"` means default assignee.
/// bdp: call jira/assignIssue
fn assignIssue(issueIdOrKey: string, accountId?: string) -> unit
```

## §3. Faults

```lumen!
/// description: Shared error outcomes on this surface, as Jira Cloud emits them.
/// normative: 400 (bad JQL, field validation — detail in `errors`), 401 unauthenticated, 403 forbidden (permission), 404 not found (also masks "no browse permission"), 429 rate-limited (read `Retry-After`). The body is Jira's `{errorMessages: string[], errors: {field: msg}}`, NOT RFC 9457.
type JiraError = {
  errorMessages: string[],
  errors:        json,
}
```

## §4. Deferred / verify

Deferred from this initial pass (Shelly to add, or induce from Atlassian's OpenAPI):
- **Field metadata reflection** (`GET /rest/api/3/field`, `/issue/createmeta`) — needed to type
  `customfield_*` and to know a project's required create fields. This is the Jira analog of
  `stdlib/reflect`: the head's own surface partly depends on the site's configuration.
- **Issue links, subtasks, worklogs, attachments, watchers, votes, changelog.**
- **Bulk create** (`POST /rest/api/3/issue/bulk`), **notifications.**
- **Projects, issue types, statuses, priorities** as their own collections.

To verify against the live API before implementing:
- **The current search endpoint.** The classic offset `/rest/api/3/search` is deprecated in
  favour of token-paginated enhanced search (`/search/jql`); confirm the exact path, params and
  pagination at implementation time — this is the most movable part of this oracle.
- Whether `editIssue`/`doTransition`/`assignIssue` truly return `204` vs an echo in your tenant.
- ADF handling policy: pass-through vs render boundary (this oracle assumes pass-through `json`).
- `statusCategory.key` enum (`new` | `indeterminate` | `done`) and the `-1` default-assignee
  convention.
- Official source of truth: Atlassian Jira Cloud platform REST API v3 reference and its OpenAPI.
