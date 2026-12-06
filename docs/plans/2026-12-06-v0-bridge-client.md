# v0 bridge: client-side work plan

**Date:** 2026-12-06 · **Code:** donnabox/beads `bridge/integration` (off `upstream-main`),
smallest possible payload · **Overall plan:** [`docs/bridge/00-index.md`](../bridge/00-index.md)

The bd side of the v0 bridge: `bd connect --protocol bdp` sends every v0 operation as a BDP
`call`. This page is the dependency graph for that work. The service side (`rust:v0`,
`bdp serve` call) is in [2026-12-06-v0-bridge-service.md](2026-12-06-v0-bridge-service.md).

## Grounding

- Every operation already carries its spec name. On donnabox/beads `main`, the 46 `wire.Op*`
  constants in `internal/httpclient/wire` equal the 46 `operationId`s in
  `internal/httpapi/spec/openapi.v0.yaml`, exactly. So the op path is `v0/<req.Op>`, with no
  lookup table and no method/path matching.
- One choke point: every operation goes through `Client.dispatch` → `Client.Do`
  (`wire/client.go`). The only other HTTP sender is `wire/stream.go` (`watchEvents`), which is
  out of scope.

## Pieces

| # | Piece | What it is | Needs | Testable without the service? |
|---|---|---|---|---|
| **K** | Contract (shared with the service side) | v0 request → `call v0/<operationId>`: argument rule, outcome rule, the open fault-code table | — | n/a |
| **C1** | Spec index | Read the embedded spec once: per operation, its path template, each parameter's location, and which query parameters are arrays | — | Yes, pure |
| **C2** | Request encoder | `wire.Request` → `call` body: path params from the template, query, body members, idempotency key | K, C1 | Yes: bd's 62 v0 request goldens become 62 `call` goldens |
| **C3** | Reply decoder | `Reply` → `out` on success; `failure`, `fault` and a bare Problem go through the existing `mapProblem` → `sentinelFor` | K (fault-code table) | Yes, hand-written reply fixtures |
| **C4** | The dispatcher | Twin of `Do`: POST `/v0/<Op>/-/call`, reuse the key on replay, read memo keyed by operation + arguments, refuse `watchEvents` | C2, C3 | Partly, with a fake HTTP server |
| **C5** | Protocol selection | `Target.Protocol` in the sidecar; opening the store picks the dispatcher; empty means v0 | Only the seam where the dispatcher plugs in | Yes, with a stub dispatcher |
| **C6** | `bd connect --protocol v0\|bdp` | The flag, the handshake over the chosen protocol (`call v0/getContext`), `"protocol"` in `--json` | C4, C5 | No |
| **HW** | Hello world | `bd show`, then `bd create`, over bdp | C6 + service side (`rust:v0`, `bdp serve` call) | — |
| **C7** | Widen to 46 | Turn on the remaining operations in chunks, ordered by the tests | HW | — |
| **C8** | Test hook | Run bd's own tests with `bdp serve` in front of each test's `bd serve` | C6 + service side | — |
| **C9** | Full suite over bdp | Every test that passes over v0 also passes over bdp | C7, C8 | — |
| **C10** | `bd call` from the CLI down | Generic call to any operation, starting with `v0/*` | C4 | Yes, against the hello-world stack |
| **C10+** | Identity and typed arguments | Path ids and `@rev` (gastownhall/beads#8714, #8715); typed arguments from the translator ([06](../bridge/06-openapi-to-lumen-brief.md)) | Upstream, Rachel | — |

## Graph

```text
K ──┬──► C2 ──┐
C1 ─┘         ├──► C4 ──┬──► C6 ──► HW ──► C7 ──┐
K ──────► C3 ─┘         │     ▲      ▲          ├──► C9
                        │     │   service       │
          C5 ───────────┼─────┘   side    C8 ───┘
          (stub seam)   │                  ▲
                        │          C6 + service
                        └──► C10 ──► C10+ (#8714/#8715, translator 06)
```

## What follows from it

- **Critical path:** C1 → C2 → C4 → C6 → hello world. C3 and C5 run alongside, so there are
  three independent pieces of work before C4.
- **No waiting on Rust.** C1–C5 go green against goldens, fixtures and a fake server. The
  service side is first needed at the hello world.
- **`bd call` starts as soon as C4 exists.** `bd call v0/getIssue …` needs neither path ids nor
  `@rev`; those, and typed arguments, are C10+.
- **The one real blocker is the fault-code table in K.** C3 can't map a `fault` to the right
  sentinel until `fault.problem.code` is settled. Until then C3 reads the verbatim v0 problem
  from the `v0` extension member, which works however the table comes out.
- **Small bd payload:** C1–C6 are new files in `internal/httpclient/wire`, plus small edits to
  `Target` and `cmd/bd/connect.go`. The v0 path isn't touched; `TestV0ClientRequestsAreFrozen`
  guards it.
