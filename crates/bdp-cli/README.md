# bdp-cli — the `lumen` CLI facade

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
