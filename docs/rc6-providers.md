# Installed Core and Stdlib

The RC6 check uses gastownhall/bdp `57f0fbefa703bc54e99109b379be9ee2859a0dbf`
and package authority `3cba332cfb16603cc965bd49fcd5eb4846c8948c`.
The earlier `02486238b82b9c41fe9bc6a6de13597902feda11` manifest generates
byte-identical installed declarations. The two manifest hashes remain pinned
separately. The RC5.1 profile uses its own catalog.

## Try a private service

```sh
cargo build --locked -p bdp-cli
target/debug/bdp --scope rust:inmem:demo serve --rc6 --bind 127.0.0.1:47128
```

From another shell in this checkout, use an explicit URL to leave your current connection alone.

```sh
bdp_demo() { target/debug/bdp --scope http://127.0.0.1:47128 "$@"; }
bdp_demo reflect
bdp_demo create --type note --body '{"title":"sample"}'
bdp_demo list
bdp_demo search sample
bdp_demo count
```

Use the returned resource ID with `bdp_demo show ID`. The client builds its
command tree from advertised inventories. `bdp reflect` displays those members.
Each member has the same representation in its inventory and at its own URL.
An installed descriptor uses the Model authority and the relative type
`Operation` or `BeadType`. Its `body.packageAuthority` identifies the package
defining the member. For example, the descriptor for `stdlib/query` is a
Model Operation defined by Stdlib.
Core show uses GET. Other installed operations take named arguments at their
own Call addresses.

RC6 list, query and count include visible intrinsic resources such as
capabilities and installed descriptors. Filters apply before limits. For
example, to list only notes from this service, run

```sh
bdp_demo list --where '[{"kind":"is-type","type":{"type":"note"},"match":"exact"}]'
```

## Provider coverage

| Rust service | Core | Stdlib | Constraints |
| --- | --- | --- | --- |
| In-memory and PostgreSQL | show, list, create, update, delete | query, search, graph, count | Versioned |
| Filesystem | Same five | Same four | Unversioned |
| Markdown Issues and PostgreSQL Issues | Same five | Same four | Four additional Issue sync calls. Markdown is unversioned |
| Git snapshot | show, list | Same four | Read-only committed tree |
| GitHub and Linear read adapters | show, list | Same four | Read-only. Use offline doubles for tests |

The Issue launcher enables the profile for both services. For standalone
example binaries set `BDP_RC6=1`. The opt-in GitHub sync experiment is a
separate writer with single-writer restrictions. The legacy v0 proxy,
Dolt and TerminusDB research crates have no verified RC6 service here.
Go Beads requires separate provider evidence. The legacy TypeScript v0.1
server and adapter remain outside this engineering cut.

List advertises a maximum of 50, compare and is-type conditions, and no
selection. Unsupported revision guards on unversioned stores fail before
mutation. Query does not support via or regex. Search ranks case-insensitive
substring occurrences in body strings. Graph follows visible local rel and
core/rel paths breadth first. Search and graph currently return references
only and reject select. Composed reads may scan the entire collection.
No transaction snapshot across pages is promised.

The generic write path cannot yet preserve a pinned package authority on
all storage backends. In particular, automatic resolution of `core/rel`
on create fails even though its descriptor is installed. For testing graph
traversal, an informal `rel` resource can carry `source` and `target` refs
in its body. This exercises traversal without proving qualified type writes.

## Reproduce

Generate a fresh Set 1 directory following scripts/set1/README.md at the
pinned BDP revision. Run the following from bdp-rs with PyYAML and jsonschema available.
The generator verifies the manifest and file digests and embeds each
referenced schema closure. Annotation, Comment, Label and KvEntry are
excluded from the generic catalog pending package cleanup.

```sh
python3 scripts/standard-members.py "$SET1"
cargo build --locked -p bdp-cli
cargo build --locked -p bdp-sync --examples
python3 scripts/check-rc51.py target/debug/bdp --rc6 --schema "$SET1/set1.schema.json"
BDP_RC6=1 python3 scripts/check-markdown-issues.py
BDP_RC6=1 python3 scripts/check-sync-engine.py
BDP_RC6=1 python3 scripts/check-github-sync.py /tmp/bdp-rc6-gh-trace.json
cargo test --locked -p bdp-trackers installed_core_reads
```

The PostgreSQL tests start disposable clusters and require PostgreSQL 17
tools on PATH. Pass `--no-pg` to the first service check to skip its cluster.

## Isolated cross-provider checks

These switches are engineering experiments. They leave the pinned wire
artifacts unchanged. Enable them on a disposable `--rc6` service only.

- `BDP_EXPERIMENTAL_DISCOVERY=1` enables provisional addressed Calls to
  `sys/packages/core/types` and `sys/packages/core/operations` with
  `{"arguments":{}}`. They return the same collections as GET and add no
  installed operations.
- `BDP_RC6_FIXTURE=empty` creates a memory service with no installed members.
  Alternatively `BDP_RC6_FIXTURE=issues` declares a synthetic `issue/task`
  that refines `issue/issue`. It does not install Issue sync.

Run `python3 scripts/check-rc51.py target/debug/bdp --rc6` to compare paged
Protocol list with Core list, query and count over all visible resources,
ordinary resources of the seeded type, and intrinsic resources. These checks
use the default RC6 service. RC6 grades discovery through HTTP GET only.
Both inventory endpoints must agree in JSON and JSONL, including empty
arrays in JSON and zero records in JSONL on the empty fixture.

Run `python3 scripts/check-rc51.py target/debug/bdp --discovery-experiment`
separately for provisional discovery Calls on empty and populated fixtures.
This experiment is deferred to RC7 and contributes nothing to RC6 totals.
