# GitHub Issues sync provider experiment

Run the Rust provider against a disposable HTTP double using Python 3.11
and the locked Rust workspace. The double runs as an ignored example test. Its transport accepts only a
local port, disables redirects, proxies and automatic retries, and takes no
credentials. The opt-in private test mode is described below. The normal GitHub example
remains read-only. No Beads connector is involved.

```sh
out=$(mktemp -d)
python3 scripts/check-github-sync.py "$out/trace.json"
cargo test --locked -p bdp-trackers -p bdp-protocol
```

From a BDP checkout at `f6fd6ccd8c03ddb097f4b27ba1573e470c87cafb` with
workspace dependencies, keeping the same absolute output directory, run

```sh
node specs/src/packages/package/check-writes.cjs --emit "$out/contracts"
node scripts/check-sync-trace.cjs "$out/contracts/split.schema.json" "$out/trace.json"
```

The trace covers guard refusal and a dropped downstream reply. The Python
assertions also cover the upstream loss and independent API mutation counts.

## Observations and limits

* Each restart changes the port. Discovery uses a repository ID URI and
  lookup verifies the configured numeric repository before using its current
  name. A replacement ID fails closed. The native API is behind the Rust
  provider. The client selects installed paths by Core authority and member.
  The example still reports its Core contract revision from the RC5.1 base.
* The mixed GitHub collection requests all states. The consumer selects
  `github/issue`, excluding pull requests. The native numeric issue ID is
  retained in the resource body alongside its current URL. Two edits at
  one timestamp change the ETag. A live walk misses a new lower ID until
  rescan. Temporary invisibility produces a miss, with no deletion.
* Both guarded attempts receive bare 501 before mutation. There is no
  comparison window to pause. The second attempt starts with a competing
  title already installed. A GET followed by PATCH cannot enforce a guard.
  Even repository lookup and the pull-request check can race a later write.
  The double provides no conditional mutation or native deduplication.
* Core writes cover issue creation and explicit, unguarded merges. Closing uses PATCH. The provider omits an atomicity
  claim. Unknown edits, upsert, revision guards and preconditions are refused.
* A flushed intent is claimed by hard link before dispatch. The key is scoped
  to one repository and one configured fixture principal. The fingerprint
  includes operation path and decoded request context. Two processes share
  the same private journal. Authorization is rechecked before replay. A
  successful reply dropped by the proxy is recovered unchanged after restart
  and an intervening edit. If the API applies a mutation and drops its own
  response, the intent remains unresolved. A retry returns bare 503.
  Keep the original key and reconcile externally. A fresh key can duplicate
  the creation.
* This requires a common durable filesystem with exclusive link creation and
  directory sync. It does not prove power-loss recovery, multiple independent
  journals, caller authentication, per-issue authorization, journal expiry,
  repository transfer continuity, live GitHub behavior or bidirectional sync.
  The experiment makes no complete change-history claim.

## Private live experiment

Use one owner and one persistent private state directory per endpoint.
Use the same absolute directory after a restart. Losing the journal or
starting a second service with a fresh directory voids replay protection.
The service uses the signed-in GitHub CLI account internally. Never pass
the GitHub credential to a BDP caller. The normal `tracker github` command
continues to expose reads only.

Normal builds have no writable target. For an authorized isolated fixture
set BDP_SYNC_REPOSITORY (owner/repository), BDP_SYNC_REPOSITORY_ID and
BDP_SYNC_OWNER_ID to the verified identities at build time. Each build
binds to exactly one repository. Keep the state directory between runs.

```sh
cargo build --locked -p bdp-trackers --example tracker
export BDP_SYNC_STATE="$HOME/.bdp-sync-fixture"
target/debug/examples/tracker github-sync 0
```

Port zero selects a fresh loopback port. Read the printed URL and send the contents of
`$BDP_SYNC_STATE/<numeric repository ID>/local-token` as a bearer token
from the local client. Keep it out of logs, command arguments and chat.
Verify the descriptor scope `urn:github:repository:<numeric repository ID>`
and resolve addresses from `/-/operations` by Core authority and member.
No live fault injection. Only the local double exercises dropped responses.

Create accepts type `github/issue` and a body with a title beginning
with the literal prefix `[bdp-sync] ` including a trailing space. Use
synthetic text only. Use `body.description` for issue text. Update
accepts a local numeric issue number as a string ID and a body edit
`{"kind":"merge","value":{"status":"closed"}}`. Keep the prefix on any
new title. The provider checks the upstream issue identity against its own
creation ledger and refuses other targets. Mentions are disabled. The GitHub
write route uses the numeric repository ID. A mismatched name, owner, ID,
repository visibility or permission fails closed. No general-purpose writes,
conditional updates or multiple caller identities are supported.

The provider reads current state before an edit to protect the synthetic
fixture boundary. That check cannot lock a GitHub issue. A concurrent
external edit can still race PATCH. Use dedicated stores and coordinate
ownership. An unresolved write returns 503 on replay. Reconcile manually
before considering any new key.

## Paired Issue mapping

Use the Core installed bindings for create, list and update. Read the
current issue by GET using its local resource ID. Allow list indexing to
lag. Match the numeric GitHub issue ID in `body.id` and retain
`body.html_url`. Preserve the raw GitHub object in `body.native`.
This is a partial Issue projection on `github/issue`. In particular a
required priority cannot be derived from an untyped repository.

| Field | Supported behavior |
| --- | --- |
| title | Synthetic prefix, single line, up to 255 characters |
| description | GitHub body, string or null |
| status | Create open, edit to open or closed |
| labels | Array of exact existing names in the first 100 repository labels, explicit replacement only |
| assignee | Single configured login or null, refuse replacement of multiple assignees |
| type and priority | Unsupported, never derive from label names |

Read `body.syncSupport` before proposing edits. Omit unrelated fields.
The old body and state input spellings remain available individually.
Never send both spellings. Verify the returned fields independently
against GitHub before advancing a sync checkpoint.

## Relationship subset at BDP 8868e438

Discover the Stdlib package via `/-/operations`. Select the exact
`body.memberName` below under the Stdlib authority. Invoke the returned
`id.id` with POST, appending `/-/call`. Supply an outer idempotency key.
The following examples show only the arguments.

| Member | Arguments |
| --- | --- |
| relationship/create | `{"type":"issue/Blocks","source":{"id":"5"},"target":{"id":"6"}}` |
| relationship/create | `{"type":"issue/ParentChild","source":{"id":"7"},"target":{"id":"5"}}` |
| relationship/list | `{}` or a nonnegative limit |
| relationship/show | `{"target":{"id":"edge-Blocks-5-6"}}` |
| relationship/delete | `{"target":{"id":"edge-Blocks-5-6"},"dryRun":false}` |

Use the returned edge ID in show and delete. The resource body contains
source and target refs. Blocks runs from dependent to blocker and
ParentChild from parent to child. Both endpoints must be local, unpinned
synthetic issues for mutation. The provider records created edges in its
private journal. Unlink only on an explicit instruction. Omitted dryRun
previews. Never translate missing inventory into deletion. Only the double
offers Related and Duplicates.

The single-writer experiment relies on GitHub for native relationship
constraints. It cannot provide transactional validation, detect a removed
and recreated identical edge, or enforce a guard against a racing editor.
Relationship list scans outgoing edges per issue. Unsupported filters,
projections, graph, update, cascade and pins remain unavailable.

## Four-call Issue binding

The opt-in sync example also installs the four Issue members from
[the experiment contract](https://github.com/gastownhall/bdp/blob/7d581486a0f4aea5fe69a1b78128886891479a3e/specs/src/packages/issue/modules/sync.lumen.md).
The earlier Core and Stdlib flows above remain available for comparison.
The four-call adapter needs neither for issue data.

Follow the Link header with relation `service` from a successful resource
GET. The service descriptor is anonymously readable. Check the configured
scope and base, then use the local bearer to fetch `/-/operations`.
Match the exact package authority below and resolve each member by
`body.memberName`. Reject duplicate or missing bindings. POST to the
returned installed ID with the Call suffix `/-/call`, JSON named arguments
and an outer idempotency key.

```json
{"scope":"uri","id":"https://pkg.gastownhall.dev/issue","rev":"7d581486a0f4aea5fe69a1b78128886891479a3e"}
```

| Member | Example arguments |
| --- | --- |
| sync/fetchIssue | `{"target":{"id":"5"}}` |
| sync/fetchIssues | `{}` |
| sync/fetchIssues | `{"since":"2026-01-01T00:00:00Z"}` |
| sync/createIssue | `{"fields":{"title":"[bdp-sync] Example","description":null}}` |
| sync/updateIssue | `{"target":{"id":"5"},"fields":{"blocked":true}}` |
| sync/updateIssue | `{"target":{"id":"5"},"addDependencies":[{"kind":"Blocks","direction":"outgoing","peer":{"id":"6"}}]}` |

The success value is one issue or, for fetchIssues, a JSON array of
issues. Use the issue number in `ref.id` and verify the immutable GitHub
database ID in `identifier` before reusing a pairing. This scope has no
revisions. The issue URL is for display. Dependency directions are
relative to the returned issue. Read both directions of Blocks and
ParentChild. Omitted observations and empty lists never authorize unlink.
Only `removeDependencies` requests removal.

Inspect `limitsFor` and `limits` on each installed member. The reserved
`status::blocked` label carries only the manual flag. It must already
exist. The adapter excludes it from ordinary labels and preserves it
during ordinary label replacement. A flag change preserves the other
labels. Graph dependencies have no effect on the flag. Only open and
closed are representable. Create accepts open and no initial edges.
Perform at most one dependency edit per update and keep field edits
separate. Single-writer coordination is essential because GitHub cannot
enforce atomic revision guards here.

The loopback exercise in `scripts/check-github-sync.py` verifies dispatch,
schema refusals, unsupported guards and fields, PR exclusion, label
preservation, explicit link changes, authorization and response replay.
A changed or lost journal requires reconciliation before any retry.

### Incremental inventory

All four operations return the native issue modification time in
`updatedAt`, floored to UTC seconds. The installed fetchIssues member
declares optional `since` and advertises `limits.since` as true. A bound
must be a Gregorian date and time in `YYYY-MM-DDTHH:MM:SSZ` form.
A null, fractional or offset bound returns HTTP 400. Omission requests
the full inventory. Use full walks when the optional input is unavailable
or the installed member advertises `since: false`.

GitHub [filters strictly after the supplied instant](https://docs.github.com/en/rest/issues/issues#list-repository-issues).
The provider requests the preceding second on every inventory page,
then checks the exact inclusive bound before fetching relationships.
At the first second of year one it walks all pages. A failed page or
missing issue time fails the walk. Repeat at the boundary and compare
content even on equal timestamps. Keep the prior checkpoint on empty
or failed walks. Full walks remain necessary for changes in visibility
and relationships that leave the issue timestamp unchanged.

Run the double with a fresh output directory to save a discovery document,
four request and reply pairs, and an inclusive inventory sample.

```sh
out=$(mktemp -d)
python3 scripts/check-github-sync.py "$out/trace.json" "$out/captures"
```

For a separate adapter, run `python3 scripts/check-github-sync.py --serve-since`
in a terminal. Use the printed loopback URL, scope `urn:github:repository:77`
and no bearer. Issues 42 and 43 share the example timestamp. Pull request
44 is excluded. Press Enter to stop the provider and discard its journal.

### Inventory latency and incomplete reads

The Issue sync provider reads up to four issues' relationships concurrently.
Each issue needs four native relationship lookups. A shared semaphore limits
these projections to 16 simultaneous relationship requests across inventories
and point reads in one process. Inventory pages still load sequentially.
The limit does not cover other processes, unrelated requests or rate quotas.
Prefer incremental walks for routine pulls and budget for periodic full
repair. Large repositories can still exceed a client's deadline.

Run `python3 scripts/check-github-sync.py --measure` for a loopback timing
sample with 101 issues over two pages and 300 ms of delay on each of 404
relationship requests. The original sequential walk took 31.394 seconds
and the bounded walk took 8.081 seconds on the same Studio. These are
single measurements with injected latency. The number of requests is
unchanged.

A missing GitHub body is an incomplete observation. An explicit JSON null
is a valid empty description. Neither a malformed issue nor a failed page
or relationship lookup yields a partial success. On error the client must
retain its prior checkpoint and retry the walk.
