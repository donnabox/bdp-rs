# bdp-cli — the `bdp` CLI

Root help (`bdp --help`, `bdp -h`, `bdp help`) and version (`bdp --version`,
`bdp -V`) work offline. With an HTTP scope, run `bdp` for live commands and
BeadTypes or `bdp reflected --help` for the service's command tree.
`bdp reflect` lists the
BeadType and Operation beads together. For the complete schemas, run
`bdp reflect --member-type type --output-mode json`.

Output defaults to text. The global `--output-mode` flag accepts `text`,
`json` (pretty), or `raw` (compact JSON), before or after the command.
Backup exports keep their JSON Lines framing. Scripts that read JSON should
select a machine-readable mode explicitly.

```sh
bdp reflect
bdp --output-mode json reflect --member-type operation
bdp list --output-mode raw
bdp core show ID --output-mode json
```

## Try the asdesired command surface

`bdp asdesired --help` shows the connected scope's reflected command tree.
Each level lists its immediate children. Use `bdp asdesired dep --help`
to browse a group and `bdp asdesired help dep add` to inspect a signature.
Help reads reflection without executing the selected operation.

The command name, parameters, defaults, filter flags, aliases and write
registrations come from live reflection. The same projected commands are
available directly under `bdp`. Under `asdesired`, client commands like
`connect` cannot shadow a provider operation. Changing scopes changes both
surfaces. No bundled command list fills in missing operations.
The CLI uses each operation's reflected id as its call address. Use
`bdp core` for direct primitives, including when `import` or `export`
also exists as a reflected operation.

To inspect the generated requests without modifying a tracker, start the
loopback echo example from the repository root.

```sh
cargo run --locked -p bdp-cli --example asdesired
```

In another shell, try the commands below. The subshell leaves your saved
connection and default type alone. The example answers discovery and Core
reads of member beads. Its package operations echo their requests and have
no backing issue store.

```sh
(
  export BDP_SCOPE=http://127.0.0.1:47353 BDP_DEFAULT_TYPE=issue/task
  bdp asdesired --help
  bdp asdesired dep --help
  bdp asdesired dep add --help
  bdp asdesired create bug --help
  bdp asdesired create bug "Fix login" -p 1
  bdp asdesired list --status open,in_progress --sort priority:desc
  bdp asdesired update demo-1 demo-2 --claim -p 1
  bdp core show sys/packages/issue/create --output-mode json
)
```

The example uses the [pinned asdesired fixture](tests/fixtures/asdesired/SOURCE.md).
The default type supplies the signature for type-specific update flags and
untyped creates. Use `--` before a title that matches a type word.
For the CLI corpus, run `cargo test --locked -p bdp-cli --test project`.
Prefer numeric priorities such as `--priority-min 1` and `--output-mode json`
for machine-readable output.

## Try real calls against a bd snapshot

The bd snapshot at `donnabox/beads@face35fe7` serves 25 package operations
while its native reflection describes the older commands. The loopback
adapter below supplies reflection from that snapshot's vendored catalog
and handler table. It answers intrinsic reads locally and forwards ordinary
calls to bd. It also mirrors explicit call provenance to the header that
this bd version reads. There is no default principal in the adapter.

Start that build of `bd serve --protocol bdp --addr 127.0.0.1:47354` in a
disposable workspace containing an issue named `exam-one`. From the bdp-rs
root, set `BDP_REPO` to a BDP specification checkout containing the revision
in the vendored PIN and `BEADS_SRC` to the source used to build bd.

```sh
out=$(mktemp -d)
python3 -I scripts/asdesired-fixture/gen.py "$BDP_REPO" --bd "$out" "$BEADS_SRC"
cargo run --locked -p bdp-cli --example bd-asdesired -- "$out/members.json" 47354 47355
```

In another shell, these commands read and modify that database.

```sh
(
  export BDP_SCOPE=http://127.0.0.1:47355
  bdp --help
  bdp reflect
  bdp show sys/packages/issue/Task
  bdp show exam-one
  bdp label add exam-one demo
  bdp label list exam-one
  bdp label remove exam-one demo
  bdp comment exam-one 'Playground check' --principal urn:bdp:test
  bdp comments exam-one
)
```

This snapshot lacks package handlers for create, update and list. It also
rejects some reflected options, including show selectors and status filters
on count. The adapter passes those errors through. Use the echo example
to inspect the projected requests for the wider catalog.

### Load a catalog snapshot

For a build with a separate catalog directory, supply an explicit manifest
of operation paths. `routes.json` is a JSON array such as
`["stdlib/show","stdlib/list","issue/summary"]`. Include at most one
implementation per command. The generator reads the signatures and schema
bundles from the directory and the issue property hints from the matching
BDP revision. The adapter checks for command collisions before listening.

```sh
python3 -I scripts/asdesired-fixture/gen.py "$BDP_REPO" "$BDP_REV" "$out" --catalog "$CATALOG" routes.json
cargo run --locked -p bdp-cli --example bd-asdesired -- "$out/members.json" 47354 47355
```

By default, every listed operation is forwarded. To inspect additional
signatures without calling them, include those paths in `routes.json` and
append `--live-routes live.json` to the adapter invocation. This second
array lists only paths implemented by the backend. The adapter marks
the rest `[Preview only]` in help and `metadata.playground.previewOnly`
in reflection. A preview returns the request and `executed: false`.
An error from a live handler always reaches the caller.

## Build

```
export PATH="$HOME/.rustup/toolchains/stable-aarch64-apple-darwin/bin:$PATH"
cargo build -p bdp-cli          # produces target/debug/bdp
```

## Picking a scope — one flag, `--scope <uri>`

`--scope <uri>` is the spec's name for the target (`bdp-cli.md` §1), and the scheme says which kind
of scope it is: an HTTP(S) **service** by URL, or a **local backend** driven in-process by the
`rust:` scheme. Both are the same `BdpScope` trait with a different scheme in front — one flag, and
the scheme is the only thing that differs. Resolution order is

```
explicit scope or -R NAME  ›  BDP_REMOTE  ›  BDP_SCOPE  ›  directory connection
  ›  legacy saved connection  ›  user fallback  ›  http://127.0.0.1:8787
```

`--store <spelling>` is a **deprecated** alias for the local backends, kept for compatibility; it
wins over `--scope` when both are given. Prefer `--scope rust:<backend>`, and expect `--store` to be
removed once callers migrate.

## Scopes by scheme

| `--scope` spelling          | backend              | revisions / ids              |
|-----------------------------|----------------------|------------------------------|
| `http(s)://host[/prefix]`   | bdp-protocol client  | whatever the peer advertises |
| `rust:fs:<path>`            | bdp-fs               | unversioned · reusable ids   |
| `rust:pg[:<conn>]`          | bdp-postgres         | versioned · permanent ids    |
| `rust:inmem:`               | bdp-inmem            | versioned · permanent ids    |

`rust:pg`'s default conn is `host=localhost port=5433 dbname=bdp user=postgres password=bdp`; a
service URL speaks **https** as well as http. The deprecated `--store` takes the same local backends
without the `rust:` prefix (`fs:<path>` · `pg[:<conn>]` · `inmem:`), plus `remote:<uri>` for a
service.

Always read `bdp scope` first. It prints both levels: the per-primitive set under `core` and the
scope-wide traits under `scope`. Those traits decide how every other answer must be read — whether
refs come back pinned, and whether a retired id answers `410` or `404`.

## Directory connections and the user fallback

```sh
bdp remote add work https://bdp.example.com
bdp connect work
bdp list --limit 2
bdp connect --show
bdp disconnect
bdp connect https://bdp.example.com
bdp disconnect

bdp remote default work
bdp remote default
bdp remote default --clear
```

Registration leaves your selection unchanged. A named connection uses that registration's login. A URL starts an independent anonymous connection, even if a name points to the same URL. You can log in to the connection with `bdp remote login` without naming a remote. Disconnect before switching between named and anonymous connections in the same directory. Disconnecting never calls logout.

The nearest directory connection applies down to the next Git or Beads workspace. `bdp disconnect` (also `bdp connect --clear`) removes only the current directory's selection. An inherited connection becomes visible again when you remove a nearer one. A broken selection fails the command. Use `-R NAME` or `--scope URI` to override it for one command.

`bdp connect rust:fs:/tmp/bdp` also selects a local backend. Existing `connection.json` records remain a fallback ahead of the user default. New directory selections do not overwrite that record. Use `bdp remote default` to inspect the user fallback independently of the current directory.

## Direct primitives

The examples below use the in-process spelling. With an HTTP scope, use
`bdp core <verb>` for direct primitive access. Projected commands such as
`bdp show` use the service's operation signatures and result shapes.

```
bdp scope
bdp create --type issue/task [--id x] [--authority a] [--body '{}'] [--metadata '{}']
bdp show <ref> [--revision <rev>]
bdp revisions <ref> [--limit N] [--cursor <c>]
bdp list [--where <filter-json>] [--limit N] [--cursor <c>]
bdp put <id> --type issue/task [--body '{}'] [--metadata '{}'] [guards]
bdp update <id> --patch '[{"op":"replace","path":"/body/status","value":"done"}]' [guards]
bdp delete <id> --force [guards]
bdp export [--where <filter-json>] [--revisions] [--limit N] [--scope-url <url>]
bdp changes [--after ORDINAL] [--limit N]
bdp apply --file writes.json
bdp walk <ref>
bdp serve [--bind 127.0.0.1:8080] [--base-url <url>]
```

Guards are request-line preconditions, never body members: `--if-revision <rev>` (`If-Match`),
`--if-absent` (`If-None-Match: *`, `put` only), `--precondition <filter-json>` (`?precondition=`).

`--where` and `--precondition` take the protocol's own filter JSON, root-addressed:

```
bdp list --where '[{"kind":"compare","field":["body","status"],"op":"eq","value":"open"}]'
```

The first path segment names a root envelope member, so `["status"]` and `["body","status"]` are
different paths and only one of them addresses the body.

### Resource pages and change ordinals

`bdp core list` and `bdp core revisions` return a resource page. In JSON mode
a page with more results looks like this.

```json
{ "items": [ { "id": {"id": "t1"}, "type": "issue/task", "body": {} } ],
  "cursor": "dDE" }
```

Repeat the same read with `--cursor dDE` or `--after dDE`. A missing cursor
marks the final page. Keep the same selection. The page size may change.
The projected `stdlib/list` and `stdlib/versions` operations return arrays.

`bdp changes --after 42 --limit 20` reads up to 20 events with ordinals
greater than 42. Resume from the last complete event's ordinal. The HTTP
binding serves JSON Lines at `GET /-/changes` when advertised. It offers
JSON replies for calls and does not advertise SSE.

On stores with a change log, the standard-library write operations record
`call-enter` and `call-leave` with a shared `callId`. Resource events appear
between them. A blocked write or dry run can have an empty frame. The
filesystem store commits boundaries under the scope's `call-frame.json`.
PostgreSQL creates `bdp_call_frames` on connection and shares the existing
resource ordinal sequence. The boundary records and resource writes commit
separately. A crash can leave an open frame.

`apply`'s `--file` is a JSON array of wire Writes. It is **not** a protocol operation — `batch` is
deferred, so this file shape is CLI-local and will change when the spec settles.

## Capability gating

A command-line usage error exits `1`. An unavailable primitive exits `3`.
Protocol faults in the 4xx range exit `4`. Other failures exit `5`. Today `apply` and `walk`/`evaluate` are unadvertised by every backend here, and
`revisions` is advertised by `pg`/`inmem` but not `fs`.

## Known gaps, so you don't go looking for them

- **`storageClass` is read liberally.** core.lumen:312 declares it as a union of three
  payload-less arms without saying how that lowers to JSON; the generated schema says a bare string,
  a live deployment emits `{"kind":"intrinsic"}`. This client emits the string and accepts either,
  pending a ruling.
- The proposed package fixture supplies `metadata.bdp.integerPrefix` for
  priority properties and parameters. Servers that omit this local extension
  accept only numeric input such as `--priority-min 1`. When present, `P1`
  and `1` bind to the same integer.
- Projected commands accept `--json` and `--long` for the full JSON value
  when those names are free. An operation's own flags take precedence.
  Use `--output-mode json` for the global spelling.

For a file per issue, see [Markdown Issue sync](../../docs/markdown-issues.md) and the `rust:issues:<directory>` backend.
