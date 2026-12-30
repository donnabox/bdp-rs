# Markdown Issue sync

## Interactive PostgreSQL bridge

Run `scripts/issue-play` on the Studio. It builds the local binaries, opens a
clean zsh in the workspace’s `issues/` directory and connects the ordinary
`bdp` client to a dedicated local PostgreSQL Issue service. Pass an optional
trusted directory as the first argument. Stop other writers before starting.
Keep the hidden `.bdp-sync/` directory private. It includes the PostgreSQL
cluster and pairing journal. Never run against untrusted database files.

```sh
bdp create --body '{"title":"Hello","description":"# First issue"}'
bdp list --where "$ISSUE_FILTER"
bdp show 1
bdp update 1 --body '{"kind":"merge","value":{"status":"closed"}}'
bdp count --where "$ISSUE_QUERY"
bdp search Hello
bdp --remote "$MD_ISSUES" list --where "$ISSUE_FILTER"
```

The launcher supplies both filters. Plain `bdp list` and `bdp count`
include visible system resources in RC6. The filtered commands above
select only issues.

Use the returned ID in place of 1. Each side assigns its own IDs. Both
services install Core show, list, create, update and delete. The CLI
defaults the create type to `issue/issue`. The default [RC6 engineering profile](rc6-providers.md)
installs Stdlib query, search, graph and count alongside all four Issue sync
calls. Set `BDP_RC6=0` before launching for the earlier plural Stdlib helpers.
Core delete commits by default. Use `bdp delete 1 --dry-run` for a preview.
Unlink dependencies before
deletion. Deleting a paired issue stops sync for reconciliation. Use
`closed` for a synchronized state change. The four Issue sync calls remain
available for the bridge. PostgreSQL retains prior field revisions, while
Markdown is unversioned. Import, export and changes are unavailable here.

The bridge checks both sides every two seconds for title, description,
status and manual blocked changes. Edit one side at a time. A conflict
stops the playground. Type `exit` for a final pass and shutdown. The data
persists and the outer shell keeps its previous connection.

## Markdown only

Use a dedicated directory of UTF-8 Markdown files on a trusted local filesystem.
The separate `rust:fs:` backend keeps its existing resource format.

```sh
cargo build --locked -p bdp-cli
target/debug/bdp serve --store "rust:issues:$PWD/issues" --bind 127.0.0.1:7345
```

In a second shell, use the installed Issue operations through reflection.

```sh
target/debug/bdp --remote http://127.0.0.1:7345 reflected issue sync create-issue \
  --fields '{"title":"Make tea","priority":2,"description":"## Supplies\n\n- Tea\n- Water\n"}'
target/debug/bdp --remote http://127.0.0.1:7345 reflected issue sync fetch-issues
```

You can also create `issues/tea.md` in an editor.

```markdown
---
id: tea
title: Choose a teapot
status: open
blocked: false
priority: 2
issueType: task
labels: [kitchen]
assignee: null
---
Find a **two-cup** pot.
```

```sh
target/debug/bdp --remote http://127.0.0.1:7345 reflected issue sync fetch-issue --target '{"id":"tea"}'
target/debug/bdp --remote http://127.0.0.1:7345 reflected issue sync update-issue \
  --target '{"id":"tea"}' --fields '{"status":"closed"}'
```

## Editing rules

- Every visible top-level `.md` file is an issue. A missing title, malformed
  file, symlink, duplicate ID or unresolved dependency fails the walk.
- New issues get a UUID as filename and ID. Handwritten files can omit
  `id` to use the filename stem. Add an explicit ID before renaming. IDs are
  permanent. Never reuse one. Use letters, digits, underscores, hyphens,
  tildes and interior periods. Quote numeric IDs.
- The YAML header requires a nonempty string title. Status defaults to
  `open`, with `in_progress`, `deferred` and `closed` also available.
  Manual `blocked` defaults to false and is independent of links.
  Priority ranges from 0 to 4. Additional YAML properties survive edits
  as data. The writer reformats YAML and discards YAML comments.
- Everything after the closing delimiter is the description, including
  blank lines and the final newline. An empty body is an empty string.
  `bodyIsNull: true` distinguishes a null description when the body is empty.
  Typing any body text overrides the marker.
- The source file stores outgoing links. A dependent points to its blocker,
  and a parent points to its child. The provider computes incoming links.
  This header fragment records a dependency on issue `water`.

```yaml
dependencies:
  - kind: Blocks
    direction: outgoing
    peer: {id: water}
```

Use one `addDependencies` or `removeDependencies` entry per update, separate
from field edits. Create issues before linking them. Only Blocks and
ParentChild are installed. A different parent must be explicitly removed first.

## Operation and recovery

This is an unversioned, single-writer installation. Use `--single-writer`
with the [sync prototype](sync-engine-prototype.md). Serialize editor saves
with sync runs. Cooperating providers lock the directory and replace files
atomically, but arbitrary editors can race a replacement. The service refuses
`ifRevision`. Keep the unauthenticated listener on loopback.

Each call scans the directory. Inclusive `since` filters on the source file's
modification time in UTC seconds. A full walk repairs missed changes from
preserved timestamps and changes to incoming links stored in other files.
Missing files never imply a sync deletion.

Keep the private `.bdp-sync/` directory with this installation. It contains
scope identity, write intents and response data. Exclude it from version control.
A completed key replays after restart. An intent without a receipt requires
reconciliation before retrying with a fresh key. Use a local filesystem with
directory locking, hard links and atomic rename support.

## Reproduce the loopback checks

```sh
cargo build --locked -p bdp-cli
cargo build --locked -p bdp-sync --example sync
python3 scripts/check-markdown-issues.py
```

The script creates disposable directories, restarts the endpoint and syncs
two independent Markdown stores. It needs no external credentials.
