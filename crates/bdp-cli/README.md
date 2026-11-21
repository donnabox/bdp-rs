# bdp-cli — the `bdp` CLI (+ the `lumen` trait facade)

Two binaries:
- **`bdp`** (canonical) — the Beads Protocol CLI: a generic, discovery-driven **rep<T> HTTP
  client** that drives any BDP backend over the wire (v0.2.3). See [the `bdp` section](#bdp--the-canonical-rept-http-client) below.
- **`lumen`** (legacy) — a hand-driving facade that drives the in-process `BdpScope` backends
  (fs/pg/terminus) directly. Documented after `bdp`.

---

## `bdp` — the canonical rep<T> HTTP client

`bdp` talks to a running BDP backend over HTTP. It hardcodes **no pack**: the operation catalog
comes from discovery (`GET /:capabilities`), so the Issue workflow is just
`bdp call issue/claim …`, not a baked-in `bdp claim`. The generic verbs are the core BDP
primitives over the rep<T> envelope `{ id, type, authority?, body, metadata?, … }`.

```
cargo build -p bdp-cli --bin bdp       # → target/debug/bdp
```

`bdp` is the canonical and only name for this Rust protocol CLI. It is **distinct from `bd`** —
the integrated Go beads product — and is intentionally NOT aliased to it; they are different tools.

Connection resolution (bdp-cli.md §1): `--scope <uri>` › `$BDP_SCOPE` › saved default
(`bdp connect <uri>`) › `http://127.0.0.1:8787`. `--scope` is canonical (BDP addresses *scopes*);
`--server` / `$BDP_SERVER` remain as deprecated aliases.

**Universal flags** (§2, on every command, generic and typed alike): `--scope`, `--principal`,
`--output-mode json|raw|text` (json = pretty default · raw = compact · text = shape-aware: lists →
a table, a singleton → a property view), the projection selectors `--include`/`--omit`/`--expand`/
`--select` (§5, client-side; empty computed members omitted by the discovery `computed` marker), and
`--if-revision` (write guard).

**Write surface** (§6, 40/N): `create` takes the INITIALIZERS (`--properties` merge-set, typed
`--<prop>`, `--set-property`, + the `/metadata` mirror); `update` takes the full **5+5** modifiers —
per sub-tree `--properties`/`--replace-properties`/`--set-property`/`--unset-property`/`--patch-properties`
and the `/metadata` mirror — plus a raw root-addressed `--patch` escape hatch, all lowering to one
JSON-Patch. Per sub-tree the key ops compose (overlapping key refused); a whole-tree op
(`--replace-*`/`--patch-*`) is exclusive on that sub-tree; raw `--patch` is exclusive with all of them.

**Introspection** (§7): `bdp scope` (the raw discovery doc), `bdp type list`/`type show <t>` and
`bdp pack list`/`pack show <p>` (convenience wrappers over the TypeDef/PackageDef descriptors;
human by default, `--output-mode json` returns the rep). **Aliases** (§8): `bdp alias
set/unset/resolve/isalias`. **Service** (§9): `bdpd serve --backend <inmem|…> [--port] [--scope]
[--default-type]` (supersedes `bdp-issue-serve`).

```
bdp connect http://127.0.0.1:8787          # validate discovery + save as default (or --clear)
bdp scope                                  # GET /sys/capabilities (caps + packs); was scope-inspect
bdp create --type issue/task --id t1 --properties '{"title":"x","status":"open","priority":1}'
bdp show t1 [--revision <rev>]             # GET /t1 → rep<T>; empty computed members omitted (§5)
bdp list [--type issue] [--where body.status=open] [--has body.assignee] [--limit N] [--output-mode text]
bdp update t1 --status in_progress --set-property owner=bob --set-metadata team=core  # 5+5 modifiers → one patch
bdp delete t1 --force [--if-revision <rev>] # a non-forced delete is a no-op preview
bdp put t1 --type issue/task --body '{"title":"x","status":"open","priority":1}' [--if-revision <rev>]
bdp revisions t1 [--limit N] [--cursor <c>] # GET /t1/revisions → a Page of the resource's history
bdp pull [<channel>] [--after <c>|--from <ord>] [--format json|jsonl|sse]  # default channel sys/changes
bdp push <channel> [--file f.jsonl | --data '<jsonl>']   # append events to a sink Channel
bdp cancel <asyncResultId>                  # POST /<id>:cancel (the Location a 202 async call returned)
bdp export [--type issue] [--where k=v] [--revisions]    # GET /bdp/export → JSONL snapshot
bdp import [--file f.jsonl | --data '<jsonl>'] [--strategy set-current|history-restore]
bdp call issue/dep/add --arguments '{"source":{"id":"t1"},"target":{"id":"t2"},"type":"Blocks"}'
bdp call issue/claim --arguments '{"issue":{"id":"t1"}}' --principal alice
```

`bdp` can **send every BDP core primitive**: get (`show`), list, create, put, patch (`update`),
delete, call (+`--async`), cancel, pull, push, revisions, export, import, and discovery
(`scope-inspect`). The client forms and sends each per the pinned route table (`/sys/*` = system
resources, `/bdp/*` = protocol operations, `:verb` = an action on a target, `/subpath` = a
projection); a scope that doesn't offer a primitive refuses it (`capability-not-supported`/4xx),
which is a backend concern, not a gap in the client.

`call`'s `--arguments` is ONE JSON object `{argName: value}` (a ref arg's value is `{"id":"…"}`),
lowered to the wire `Request.arguments` list. The reply's `outcome` is the `{kind}`-tagged
Outcome (`success`/`failure`/`fault`/`canceled`); HTTP status mirrors the arm (200/409/…). Errors
print the RFC 9457 Problem and exit non-zero (4 = client, 5 = server, 3 = not-implemented).

### Typed pack commands (generated from discovery)

`bdp` also grows **typed subcommands at runtime** from whatever packs the connected service
advertises in `GET /sys/capabilities` — the CLI hardcodes no pack. Against the Issue backend:

```
bdp issue --help                  # lists create + every advertised issue operation
bdp issue create "<title>" --kind bug -p 1 -a alice [--id bug-1]   # typed flags from the schema
bdp issue claim <ref> --principal alice
bdp issue close <ref> --closeReason fixed
bdp issue ready                   # the claimable frontier
bdp issue dep add <source> <target> [--type Blocks]   # nested op paths → nested subcommands
bdp issue stats
```

Positional args, `-s/-p/-d/-a` aliases, and defaults (`status`→open, `priority`→2) all come from
the service's `cli` hints; the operations and their domain-error sets come from the op signatures.
Point `bdp` at a different service with different packs and the command surface changes to match.

**Placement & naming** honor the catalog's `cli` hints: a pack with `cli.mount: "/"` mounts its
commands **flat** at the top level, so the Issue pack gives `bdp ready`, `bdp claim <ref>`,
`bdp create "<title>"` directly (no `bdp issue …` prefix). Each op's `cli.name` is its command name
(spaces nest: `issue/dep/add` → `bdp dep add`). The create **type is required** — `--type <path>`
(any type, raw `--body`) or `--kind <leaf>` (a pack subtype); a bare `create` faults listing the
creatable types. A `task`-style default is a **deployment** setting (`$BDP_DEFAULT_TYPE`), never a
catalog hint.

**Edge sugar** (`cli.edge`): a type can declare create-time relationship flags. The Issue pack gives
`bdp create "<title>" --kind bug --blocks <ref>` (this issue blocks `<ref>`) and `--blocked-by <ref>`
(this issue is blocked by `<ref>`) — the CLI creates the issue, then adds the Blocks dependency.

**Static bootstrap:** the catalog (`crates/bdp-cli/catalog.json`, same shape as `/sys/capabilities`)
is bundled at build time. When a live endpoint is unreachable, `bdp` renders its typed commands from
this static catalog — so `bdp ready --help` works offline, and it's the basis for build-time codegen
of statically-checked commands.

Pair it with the reference backend in this workspace:
`bdp-issue-serve --port 8787` (crate `bdp-issue`), then `bdp scope-inspect`.

---

## `lumen` — the in-process trait facade (legacy)

A hand-driving CLI over the shared `BdpScope` trait, so the team can exercise any backend by
hand to test. Sibling to the HTTP facade (`bdp-protocol`): same trait, different front end.
Output is the JSON wire rep (reusing `bdp-protocol`'s wire DTOs), so it matches the HTTP facade
and is easy to diff.

## Build & run

```
export PATH="$HOME/.rustup/toolchains/stable-aarch64-apple-darwin/bin:$PATH"
cargo build -p bdp-cli          # produces target/debug/lumen
```

## Picking a backend — `--store`

| spec                  | backend     | notes                                                        |
|-----------------------|-------------|--------------------------------------------------------------|
| `fs:<path>` (default) | bdp-fs      | embedded, no external deps; non-versioned (write refs rev=None) |
| `pg[:<conn>]`         | bdp-postgres| default conn `host=localhost port=5433 dbname=bdp user=postgres password=bdp` |
| `terminus:<path>`     | bdp-terminus| get/put only                                                 |

## Commands — `lumen bd <verb>` (each maps 1:1 to a BdpScope primitive)

```
lumen --store fs:/tmp/store bd put note-1 --kind task --type BeadType/task \
      --properties '{"title":"hello","done":false}'   # → the pinned ref
lumen --store fs:/tmp/store bd show note-1 [--revision <rev>]  # get → the Bead wire rep
lumen --store fs:/tmp/store bd list                            # list → [refs]
lumen --store fs:/tmp/store bd create --kind task --type BeadType/task [--id x] --properties '{}'
lumen --store fs:/tmp/store bd patch note-1 --patch '[{"op":"replace","path":"/properties/done","value":true}]' [--if-revision <rev>]
lumen --store fs:/tmp/store bd delete note-1 [--if-revision <rev>]
lumen --store fs:/tmp/store bd apply --file writes.json        # atomic write-set (array of wire Writes)
lumen --store fs:/tmp/store bd changes [--limit N]             # the changefeed
lumen --store fs:/tmp/store bd walk note-1                     # traversal (graph capability, via evaluate)
```

`apply`'s `--file` is a JSON array of wire Writes, e.g.:
```json
[
  {"bCreate": {"draft": {"kind":"task","type":{"id":"BeadType/task"},"properties":{"title":"a"}}}},
  {"bPut": {"resource": {"id":"note-9"}, "body": {"kind":"task","type":{"id":"BeadType/task"},"properties":{"title":"b"}}}}
]
```

## Capability gating

Each backend declares its supported primitives via `capabilities()`. An op a store lacks exits
`3` with a clean `<op>: not implemented by this store` on stderr (e.g. `bd changes` on fs, or any
write on terminus) — distinct from a real `BdpError` (exit `1`). This is the CLI counterpart of
the HTTP facade answering `501`.

## Notes
- `bd show` prints a Bead's `storageClass` as a synthesized `{"durable":{"versioned":true}}` — the
  shared wire DTO fabricates it because the trait `Representation::Bead` carries none (see
  `bdp-protocol/NOTES.md` §D). Cosmetic; unrelated to the store's actual versioning.
- This is a hand-driving test facade, not a conformant CLI.
