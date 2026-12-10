# Bridge: bd's v0 operations over BDP `call`

Mechanical tunnel of bd's v0 operations through BDP `call`. No editorial judgement; see what
breaks. Every BDP primitive except `call` is ignored. Translation tables come from bd's
`openapi.v0.yaml` (46 operations). The first slice verifies the 5 operations `bd show` and
`bd create` send.

## Where

- **Everything defaults to donnabox/bdp-rs:** code, docs, issues, test harness. Branch
  `bridge/integration` (off `main` `87b78f812`).
- **bd side: the smallest possible payload** (04 and 05 only), on donnabox/beads
  `bridge/integration`, off `upstream-main` (= gastownhall/beads `main`, `c9d5848a9`).
  Getting code into bd's main is slow.
- gascity/beads is not involved.
- Feature branches come off each repo's `bridge/integration` and merge back into it.
- Work plans (dependency graphs) live in `docs/plans/`:
  [client side](../plans/2026-12-06-v0-bridge-client.md), [service side](../plans/2026-12-06-v0-bridge-service.md).

## Issues

| # | Code in | Issue | Depends on |
|---|---|---|---|
| 01 | bdp-rs | [`rust:v0` scope, table from the OpenAPI spec](01-bdp-rust-v0-scope.md) | — |
| 02 | bdp-rs | [`bdp serve` dispatches `call`](02-bdp-serve-call.md) | — |
| 03 | bdp-rs | [`RemoteScope` sends `call`](03-bdp-remote-call.md) | 02 |
| 04 | beads | [BDP dispatcher (twin of `wire.Client.Do`)](04-bd-bdp-dispatcher.md) | 01, 02 |
| 05 | beads | [`bd connect --protocol v0\|bdp`](05-bd-connect-protocol.md) | 04 |
| 06 | Rachel's call | [OpenAPI → Lumen translator (brief)](06-openapi-to-lumen-brief.md) | — |

06 runs in parallel and is off the hello-world critical path: `rust:v0` v1 reads the OpenAPI
directly, then switches to the translator's Lumen output, cross-checked against it first.
Discovery/reflection and typed `bd call` arguments depend on 06. The hand-written oracle it is
diffed against is in [`induced-v0/`](induced-v0/README.md).

## Phases

| Phase | Work | Done when |
|---|---|---|
| P0 Harness | One script starts the stack: temp `bd init`, then `bd serve`, then `bdp serve --scope rust:v0:…` | Humans and every end-to-end test use it |
| P1 bdp `call` plumbing | 02, 03, tested first with a test-only echo scope | `bdp call` round-trips without v0 |
| P2 `rust:v0` | 01: generator and table, argument and outcome translation | `bdp call v0/getIssue` returns the issue |
| P3 bd dispatcher | 04, 05 | Hello world: `bd show`, then `bd create`, over bdp |
| P4 Widen | Remaining operations in chunks, ordered by the test suite | All 46 run over bdp (`watchEvents` stays v0, or moves to `pull`) |
| P5 `bd call` | Generic call from the CLI down; identity (path ids, `@rev` references) lands first | `bd call v0/getIssue …` and a first non-v0 operation |

## Test strategy, cheapest first

1. **Rust unit:** the generator emits exactly 46 rows, held in a golden table file. Translation
   is tested per argument kind against a stub HTTP server. Outcome mapping is tested per status.
2. **Go unit:** each of bd's 62 v0 request goldens (`internal/httpclient/testdata/v0_wire/`)
   goes through the BDP dispatcher; the resulting `call` bodies are held as goldens.
3. **Round trip across both repos:** golden v0 request → Go dispatcher → `call` body → Rust
   `V0Scope` → v0 request. The result must equal the original, apart from expected header
   differences.
4. **Envelope conformance:** both sides validate every `Request` and `Reply` against core's
   generated JSON Schema. Round trips alone can't catch both ends agreeing on an envelope the
   spec doesn't allow.
5. **The ultimate harness:** every gastownhall/beads test that passes over `bd connect` (v0)
   also passes over `bd connect --protocol bdp` through `bdp serve`. Byte-identical is a
   stretch goal; passing is the bar.
   - The served corpus (`backend/http/corpus`, 161 shapes) is the core of it. Each shape
     already compares served output with embedded output and records its v0 transcript.
   - Report coverage as tests passing over bdp vs over v0, plus the skip count. A test that
     silently skips must not read as a pass.

## Hello world

Runnable as [`scripts/bridge/hello-world.sh`](../../scripts/bridge/hello-world.sh) `<bin dir holding bd and bdp>`.
It picks free ports, keeps logs, and stops only the servers it started. The steps by hand:

```bash
mkdir service client

# SERVICE SIDE
# bd serve refuses embedded Dolt (use --server) and workspaces under /tmp (use $TMPDIR)
cd service
bd init --prefix xx --server
bd create "Hello, world" --id xx-foo
bd serve --addr 127.0.0.1:54321
bdp --scope rust:v0:http://127.0.0.1:54321 serve --bind 127.0.0.1:12345

# CLIENT SIDE: bdp CLI (01, 02, 03)
cd ../client
bdp connect http://127.0.0.1:12345
bdp call v0/getIssue --arg id=xx-foo

# CLIENT SIDE: bd over v0, then over bdp (04, 05)
bd connect http://127.0.0.1:54321
bd show xx-foo
bd connect http://127.0.0.1:12345 --protocol bdp
bd show xx-foo
bd create "Hello again" --id xx-bar
```

## Open

- The fault-code table (01). Pending: are these HTTP status codes or something else?
- Layer 5 needs a way to run bd's existing tests with `bdp serve` in front of each test's
  `bd serve`. That is a test hook in beads, so it adds to the bd-side payload. Size it when
  P4 starts.
