# bd connect over BDP: run beads' v0 HTTP test tiers through the bridge

**Goal.** gastownhall/beads' own tests for v0 HTTP connect mode pass when the client reaches
`bd serve` through `bdp serve --scope rust:v0:…` with `bd connect --protocol bdp`. Only the tiers
that run in v0 HTTP connect mode are in scope, not the whole suite.

**Base.** gastownhall/beads `main` = `c9d5848a9` (unchanged since 2026-12-01; donnabox/beads
`upstream-main` and `bridge/integration` already sit on it). The bd side is the bridge stack on
donnabox/beads (beads#378–#380, `wire.ProtocolBDP`: every v0 operation as `call v0/<op>`;
`watchEvents` refused with `ErrUnsupportedOverBDP`).

## The population (measured at c9d5848a9)

Five Bazel targets run v0 HTTP connect mode. All five are on pr.yml's required gate.

| Tier | Target | CI lane | Client | Tests | Insertion point |
|---|---|---|---|---|---|
| **D** | `//backend/http/corpus:corpus_served_test` | `bazel-embedded` | `bd connect` subprocess | 152 shapes in 4 parts (`TestServedCorpusPart1..4`), plus current-capability and gate-check | `corpus_test.go:400-404`, between the reference proxy and the client |
| **E** | `//cmd/bd:bd_proxied_test` | `bazel-proxied` | `bd serve` + `bd connect` subprocesses | 3 parity tests (search routes, molecule lifecycle, `bd_connect` delete subtest) | `startServe` (`serve_proxied_integration_test.go:64`) |
| **A** | `//backend/http:http_served_test` | `bazel-embedded` | `bd connect` subprocess | 39 `TestE2E_*` of 68 (29 are unit) | `startE2EServerWithStore` return (`e2e_cli_test.go:774`) |
| **B** | `//internal/httpclient:httpclient_served_test` | `bazel-embedded` | in-process Go client | 578 served tests (of 951 in the package) | `servedWireOptions` (`served_protocol_seam_test.go:70`, scan-enforced; its comment already says "the BDP client-transport slice sets opts.Protocol here") |
| **C** | `//internal/httpclient:httpclient_served_provider_test` | `bazel-doltserver` | in-process Go client | 170 (curated `-test.run` over B's harness, provider source) | same as B |

In every tier but E the server is in-process (`httpapi.Listen` over embedded Dolt, because
`bd serve` refuses an embedded store), so the `bd serve` URL is the listener's `srv.Addr()`.

**Out of scope:** the v0 wire goldens (`v0_wire_golden_test.go`, 62 goldens), the
`internal/httpclient/wire` unit package (173), httpclient's ~365 non-served units,
backend/http's 29 unit tests, the corpus static tests, and `watchEvents` (no served test streams;
only the unit `watch_test.go`). These pin v0 bytes. Running them over BDP measures nothing.

## Order (cheapest signal first)

1. **D, the corpus.** Its README calls it "the working definition of bd fully supports a remote
   HTTP backend", and it compares every shape's served output with embedded. It is the headline
   number: shapes passing over bdp vs over v0, and the skip/pending delta.
2. **E.** Three subprocess parity tests with a real `bd serve`: the closest to the hello-world
   stack, so they are the first to run.
3. **A.** Behaviour e2e. 14 of 19 e2e files assert exact v0 request lines or counts through a v0
   proxy; those assertions hold only if the translator makes the same v0 calls bd would.
4. **B and C.** 748 in-process contracts. Flip `servedWireOptions` to `Protocol: ProtocolBDP` and
   point `base` at a per-env `bdp serve`. This tier is the largest and the most likely to
   surface translation gaps argument by argument.

## Topology

```
bd (ProtocolBDP) ──call──▶ bdp serve --scope rust:v0:<v> ──v0──▶ [test's v0 proxy] ──▶ httpapi server
```

The tests' own proxies (corpus reference proxy, counting/masking proxies in A) understand only
v0, so the translator goes on the **client side** of them. `<v>` is the proxy's address, not the
server's. Transcripts and request pins then still see v0 requests.

## Known gaps before the first run

| Gap | Where it bites | Fix lives in |
|---|---|---|
| Bearer token to bd: the corpus server runs non-loopback with token-file auth | D | **Already configurable**: rust:v0 sends `BDP_V0_TOKEN` as `Authorization: Bearer` (the translator holds the upstream credential; it does not forward the caller's). The harness sets it. |
| rust:v0 sent no `User-Agent` | D: the reference proxy counts and records only `bd/<ver> bd-http-backend/v0` (`subjectUserAgent`, `reference_proxy_test.go:157`); translator requests read as foreign, so request pins and transcripts see zero requests | **Fixed**: rust:v0 sends `bdp-v0/<version>` (donnabox/bdp-rs#39); the harness accepts it as the subject when the front is on (donnabox/beads `bridge/corpus-over-bdp`) |
| The corpus token is keyed to the address (`BEADS_HTTP_TOKEN=<addr>=token`) | D | **Fixed** in the harness: it is keyed to the address bd connects to, which is the translator's |
| `servedProtocolForbids` fails a v0-mode client that touches `/bdp` | B, C | beads harness: flip the witness when the tier runs over BDP |
| Raw `GET /v0/beads/events` dials around the client (`served_journal_derived_actor_test.go:207-221`, plus 7 other served files with raw requests) | B | these bypass bd, so they still pass; they just don't exercise BDP. Count them apart |
| The claim-skew fakes are v0-only by design (`served_protocol_seam_test.go:221-230`) | B | exclude them, and name them in the report |

## The beads-side payload (test-only)

One opt-in env var, e.g. `BEADS_TEST_BDP_FRONT=<path to bdp>`. When set, each of the five seams
starts `bdp --scope rust:v0:http://<addr> serve --bind 127.0.0.1:0`, waits on its own pid, uses
its address, and adds `--protocol bdp` to `connect`. When unset, nothing changes, so the v0 run
is the control. No production code changes.

## How we measure

- Run each tier twice from the same checkout, with and without `BEADS_TEST_BDP_FRONT`.
- Report passing / failing / skipped over v0 and over bdp, as numbers per tier.
- A test that passes over v0 and fails over bdp gets a gastownhall/bdp `bdpbridge` issue (or a
  bridge fix), as with hello world.
- Count `--- SKIP` per tier, so a silent skip can't read as a pass.

## Where it runs (open)

`bazel-embedded` and `bazel-proxied` are remote-execution-only in CI, so the fork's CI can't run
them as-is. Options:

- local `bazel test --config=embedded` with `bdp` passed in by `--test_env`, slow but faithful;
- or iterate with `go test` locally, then confirm under Bazel.

beads' rules tell agents to use Bazel only.

Done when: Tier D's served-vs-embedded result over bdp matches its v0 result, every gap above is
either fixed or filed, and the four tiers have a bdp/v0 pass count recorded here.
