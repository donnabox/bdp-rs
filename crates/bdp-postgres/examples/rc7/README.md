# PostgreSQL RC7 type storage experiment

Run from the bdp-rs root with PostgreSQL 17 tools on PATH and a normal
non-root account. The script creates, restarts and removes a private
Unix-socket-only cluster. No existing database or service is needed.

```sh
cargo build --locked -p bdp-postgres --example rc7
python3 scripts/check-rc7-postgres.py
```

[The check](../../../../scripts/check-rc7-postgres.py) is a runnable client.
Each invocation of `target/debug/examples/rc7 /absolute/socket/directory`
reads one JSON command from stdin as PostgreSQL user fixture in database
postgres. Only use an empty disposable cluster. Send `{"op":"init"}` once,
then [catalog.json](catalog.json) as one install request. Try these commands
one per invocation, in order.

```jsonl
{"scope":"sample","viewer":"reader","op":"resolve","type":"Foo"}
{"scope":"sample","viewer":"reader","op":"create","generation":1,"key":"a1","id":"a","type":"Foo","body":{"summary":"Hello","text":"Entire text"}}
{"scope":"sample","viewer":"reader","op":"markdown","id":"a"}
{"scope":"sample","viewer":"reader","op":"list","filter":{"type":"Card"}}
{"scope":"sample","viewer":"reader","op":"update","generation":1,"key":"a2","id":"a","ifRev":1,"guard":{"type":"Card"},"body":{"summary":"Edited","text":"Entire text"}}
{"scope":"sample","viewer":"reader","op":"show","id":"a","rev":1}
```

## Boundary and assumptions

This is a storage harness with its own schema and private JSON vocabulary.
The frozen server, wire protocol and migrations remain unchanged. A trusted
loader supplies complete lowered packages, source identities, resolved imports,
includes, normative requirements, bindings and viewer lists. Immutable package
comparison uses JSONB equality over that input. Source verification, caller
authentication, row permissions and replay authorization belong upstream.
Viewer lists control type lookup only. All fixture documents are readable.
The type resolver accepts a narrow ASCII HTTPS/URN subset pending #991.
It compares exact spellings and never dereferences them.

An install replaces the scope's bindings in one transaction. Retained package
definitions and inclusive parent chains support old revisions after unmount.
Only the active binding generation is stored. All writers take the same
exclusive scope lock. Readers take a shared lock. Successful keyed retries
return the saved receipt before resolving a name again. A new write needs the
current generation. A guard checks the old head after revision validation.
List, query and count here exercise only type selection over fixture rows.
A false guard produces a local 412 diagnostic. There is no HTTP endpoint.

The private field representation uses literal keys `extern.bdp.title` and
`extern.bdp.body`. The loader resolves
these to distinct direct stored strings named by `titleProperty` and
`bodyProperty`. An explicit selector can replace an inherited selector.
The fixture's `optional` and `nullable` booleans independently permit omission
and explicit null. Both default to false.

The `markdown` command accepts the same ID and optional revision as `show`
and returns a JSON string. The harness assumes every body field is readable.
A nonempty title becomes an escaped heading. Body strings move verbatim
into the text, including an empty string. Missing fields stay absent.
Nulls, empty titles and other fields stay in the JSON object between YAML
front matter delimiters. The logical JSON body survives intact.

Updates replace a supplied body and preserve omitted body or type.
Explicit null types, informal types, reference indexing, dependencies and
relationship handling are outside this exercise. No general schema validation
or production migration is implied.

## Memory experiment

Install [memory.json](memory.json) after init. This trusted fixture models the
field-based draft and has its own private authority. The same checks run via
the PostgreSQL script above. For example, try these in a fresh scope.

```jsonl
{"scope":"memory","op":"create","viewer":"reader","key":"b","generation":1,"type":"Policy","id":"B","body":{"title":"Example","body":"**New**"}}
{"scope":"memory","op":"create","viewer":"reader","key":"a","generation":1,"type":"Memory","id":"A","body":{"body":"","supersededBy":{"id":"B"}}}
{"scope":"memory","op":"show","viewer":"reader","id":"B"}
```

Show, list and query return a separate computed object. Writes and replay
receipts contain stored values only. The harness checks a complete scope
snapshot under the writer lock before committing. This favors correctness on
small fixtures and does a full scan. An invalid graph fails closed. Inverse
sets use deterministic ID order. Status is descriptive and has no effect on
current. Requirements may be omitted and are treated as an empty set.
Supersession and containment reject cycles independently. Local floating
links use exactly one id key. SubjectTo, historical traversal, deletion,
retyping and general reference semantics remain open.

### Compare the filesystem fixture

```sh
cargo build --locked -p bdp-postgres --example rc7 -p bdp-fs --example rc7_memory
python3 scripts/check-rc7-postgres.py --both
```

Use `--filesystem` to run just the file checks. The isolated
[filesystem example](../../../bdp-fs/examples/rc7_memory.rs) takes a fresh
private directory instead of a socket path. Start with the Memory install
request directly. It accepts only this fixture, its single scope, current
reads, type-only filtering and create/update with optional revision checks.
It uses a directory-wide advisory lock and publishes each JSON record
and its receipts together by atomic rename. Writers must cooperate. Markdown
is a read projection. Neither example modifies the RC6 providers.

The [shared checks](../../../../scripts/rc7_memory.py) compare the same
nine-resource snapshot before racing writers. They compare stored rows
and receipts or file bytes across refused writes, reads, restart and replay.
The last check intentionally corrupts a disposable link to exercise
unresolved reads.

## PostgreSQL Issue playtest

Use the same disposable PostgreSQL setup as above. After init pipe
[issue.json](issue.json) once to the example. Use a fresh database for this
version. [The console checks](../../../../scripts/rc7_issue.py) run inside
`python3 scripts/check-rc7-postgres.py`. Each request below is one invocation
of `target/debug/examples/rc7 /absolute/socket/directory` with JSON on stdin.

```jsonl
{"scope":"issue","viewer":"reader","generation":1,"key":"a","op":"create","id":"A","type":"Issue","body":{"title":"Ship"}}
{"scope":"issue","viewer":"reader","generation":1,"key":"b","op":"create","id":"B","type":"Issue","body":{"title":"Test"}}
{"scope":"issue","viewer":"reader","generation":1,"key":"ab","op":"depAdd","id":"A","dependency":{"target":{"id":"B"},"kind":"blocks","threadId":"qa","metadata":{"source":"demo"}}}
{"scope":"issue","viewer":"reader","op":"depList","id":"B","direction":"up"}
{"scope":"issue","viewer":"reader","op":"blocked"}
{"scope":"issue","viewer":"reader","generation":1,"key":"finish","op":"bulk","commands":[{"op":"close","id":"B","ifRev":1},{"op":"close","id":"A","ifRev":2}]}
{"scope":"issue","viewer":"reader","generation":1,"key":"again","op":"reopen","id":"A"}
{"scope":"issue","viewer":"reader","op":"show","id":"A"}
```

- `list`, `ready` and `blocked` return documents. Ready selects open,
  unblocked work outside deferral and sorts by priority then ID. A blocked
  parent propagates blocking. Only direct blockers and open children prevent
  normal closure. A claim held by a different actor also prevents closure.
  `force:true` skips those checks and always respects the source revision.
- `update` merges supplied body fields. Use `parent:{"id":"P"}` to reparent
  or null to detach. A parent-child dependency also sets the parent, refusing
  a second parent. `depRemove` takes a target ref. Dependency records appear
  in `computed.dependsOn`. One source-target pair admits one kind.
  `relate` and `unrelate` take a target ref and change both sides atomically.
- Direction down follows outgoing links and up follows incoming links.
  `tree` returns breadth-first id/depth rows, visiting each ID once.
  `cycles` reports scheduling loop witnesses. Every write rejects mixed
  blocks, conditional-blocks and child-to-parent cycles. Waits-for uses
  all-children by default, supports any-children and boolean also_blocks,
  and stays outside scheduling cycle checks.
- `claim` takes assignee. `release` uses viewer as the actor.
  `defer` optionally takes until as a future UTC second. Explicitly update
  status to open to resume. No background timer runs.
- Bulk takes ordered write commands sharing one transaction, viewer,
  generation and replay key. Each step checks its own optional ifRev.
  The result holds each step's document at that point. A failure rolls back
  the whole group. A replay returns original results even after restart.

This isolated fixture exercises selected Beads issue behaviors. It serializes the scope and scans current heads. Revisions cover
all stored edits. Derived-only changes leave revisions alone. The experiment
trusts the supplied viewer, uses caller-chosen IDs, and omits authentication,
native leases, templates, pins, custom workflows, event history, automatic
defer expiry, cross-store links and external dependencies. Reopen accepts a
reason without recording an event. These commands use a private local JSON
interface. No RC6 wire or provider path is changed.
