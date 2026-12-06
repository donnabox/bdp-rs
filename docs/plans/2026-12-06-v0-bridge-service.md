# v0 bridge: service-side work plan

**Date:** 2026-12-06 · **Code:** donnabox/bdp-rs `bridge/integration` · **Overall plan:**
[`docs/bridge/00-index.md`](../bridge/00-index.md) · **Client side:**
[`2026-12-06-v0-bridge-client.md`](2026-12-06-v0-bridge-client.md)

The bdp-rs side of the v0 bridge. A new `rust:v0:<url>` backend implements `BdpScope::call` by
sending v0 HTTP to a vanilla `bd serve`. `bdp serve` puts it behind BDP `call`, and
`RemoteScope` lets `bdp call` reach it. No Go.

## Grounding (bdp-rs `bridge/integration`, measured 2026-12-06)

- **`call` is not wired anywhere.** `BdpScope::call` defaults to not-implemented
  (`crates/bdp-primitives/src/lib.rs:1865`). `bdp serve` answers `Route::Call` with
  `not_offered` (`crates/bdp-protocol/src/server.rs:187`). `RemoteScope` has no `call`. The
  route itself already parses: `POST /{opPath}/-/call` → `Route::Call` (`route.rs:146`).
- **`bdp call` already builds a `Request`** (`crates/bdp-cli/src/main.rs`), but no backend
  answers it.
- **A new backend is a small change in the CLI.** `open_store` (`main.rs:522`) strips `rust:`
  and matches on the kind. `Backend` is an enum with four arms; `serve` is generic over
  `BdpScope`. A `V0` arm touches about four match sites.
- **An HTTP client is already a dependency.** `bdp-protocol` uses `reqwest` 0.13; `V0Scope`
  uses the same one.
- **A guard test assumes `call` is refused.** A test in `crates/bdp-protocol/src/wire.rs`
  (about line 2540) fails on any call-pack fault code, and its message says the binding answers
  `Route::Call` with `not_offered`. Wiring `call` means updating it. Our faults must use only
  Core `ProblemCode`s, which that guard already enforces.
- **How `call` is advertised is unsettled.** Discovery says `call`'s caps record "is packaged",
  not a `CoreCapabilities` field (`wire.rs` about line 2693). `RemoteScope` needs a rule for
  when to send `call`.

## Pieces

| # | Piece | What it is | Needs | Testable without bd? |
|---|---|---|---|---|
| **K** | Contract (shared with the client side) | v0 request ↔ `call v0/<operationId>`: argument rule, outcome rule (409 + declared code → `failure`, else `fault`), fault-code table | — | n/a |
| **S1** | Spec + table | Vendor `openapi.v0.yaml` (gastownhall/beads `c9d5848a9`, sha256 `f0619771`) and generate a 46-row table: method, path template, each parameter's location and type, codes per status | K | Yes: golden table, exactly 46 rows |
| **S2** | Argument translation | `call` arguments → path / query / body / header, by spec name | S1 | Yes, against a stub HTTP server |
| **S3** | Outcome translation | v0 status + problem → `success` / `failure` / `fault`; the v0 problem rides as the `v0` extension member | S1, K (fault-code table) | Yes, per status, against a stub |
| **S4** | `V0Scope` + `rust:v0:<url>` | New crate `bdp-v0`: `call` = S2 + one `reqwest` round trip + S3. Add the `Backend::V0` arm in `open_store` | S2, S3 | Partly (stub); first real run needs `bd serve` |
| **S5** | `bdp serve` dispatches `call` | `Route::Call` → `scope.call`; `Request`/`Reply` on the wire; update the guard test; advertise `call` | Q2 | Yes, with a test-only echo scope |
| **S6** | `RemoteScope::call` | POST `Request`, read the outcome from `kind`; a bare Problem keeps its status and exit code | S5 (for end to end) | Yes, against a fake server |
| **S7** | Harness script (P0) | One script: temp `bd init`, `bd serve`, `bdp serve --scope rust:v0:…` | S4, S5 | — |
| **HW** | bdp hello world | `bdp connect`, then `bdp call v0/getIssue --arg id=xx-foo` | S4, S5, S6, S7 | — |
| **S8** | Round trip across repos (test layer 3) | Go `call` goldens (client C2) → `V0Scope` → v0 request equals bd's original v0 golden | S2, client C2 | — |
| **S9** | Envelope conformance (test layer 4) | Every `Request`/`Reply` validated against Core's generated JSON Schema | S5, S6 | Yes |
| **S10** | Translator cross-check | Table source switches from the OpenAPI to the translator's `v0.lumen` (row 06); both derivations must agree first | S1, translator | — |

## Graph

```text
K ──► S1 ──┬──► S2 ──┐
           │         ├──► S4 ──┐
K ─────────┴──► S3 ──┘         ├──► S7 ──► HW ──► (joins the client hello world)
Q2 ──► S5 ──┬──► S6 ───────────┘     ▲
            │                        │
            └──► S9            S4 + S5
S2 + client C2 ──► S8
S1 + translator 06 ──► S10
```

## What follows from it

- **Critical path:** K → S1 → S2/S3 → S4 → HW. S5 → S6 is a second, independent chain; it only
  has to be done by the time S4 is.
- **Two parallel tracks inside bdp-rs:** the `V0Scope` track (S1–S4) never touches
  `bdp-protocol`, and the `call` plumbing track (S5, S6) never touches v0. They meet at S7.
- **Nothing waits on bd until S4's first real run.** S1–S3, S5, S6 and S9 go green against
  goldens, stubs and an echo scope.
- **The client side meets us at S8 and at the hello world.** S8 is the cheapest cross-repo
  check: it needs only the Go `call` goldens, not a running bd.

## Open

1. **Q1, fault-code table (K).** Which Core `ProblemCode` each non-409 v0 response becomes.
   Until it's settled, S3 can emit a placeholder Core code; the verbatim v0 problem in the `v0`
   member carries the real answer to the bd client either way.
2. **Q2, how `call` is advertised.** Discovery treats `call`'s caps as packaged, not Core. What
   should `bdp serve` advertise for a scope that implements `call`, and what does `RemoteScope`
   check before sending? This is a core spec question, so it goes to Lydia.
3. **Q3, generator form (S1).** Recommend a checked-in generated table plus a test that
   regenerates it from the vendored spec and diffs. That keeps YAML parsing out of the build.
   The alternative is a `build.rs`.
