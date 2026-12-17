# scripts

Operational scripts for `bdp-rs`.

## `nightly-crosscheck.sh`

Validates this tree's **served** read responses against the spec's own generated JSON Schema, at a
**pinned** spec revision, and reports how far that pin is behind the wire. It serves each local
backend (`inmem`, `fs`, `postgres`) over HTTP, seeds a resource through the server, then runs
`bdp-crosscheck` — which shares no wire code with the thing it measures — letting a third-party
JSON Schema implementation decide pass/fail.

The probes validate discovery, the capability body, resource pages, and
individual change events. Where the scope offers reflection, the check also
validates the reply, each member envelope and the schema for its declaration.
The route check resolves `changes` from the pinned OpenAPI document.

Four design rules, each guarding a way the check could lie:

1. **Pinned, not "against main"** — measuring against a moving target makes a green run meaningless. The pin is [`spec-pin`](spec-pin); it moves only by deliberate hand work.
2. **Staleness is an output** — the pin→main delta on the wire-bearing paths is reported *before* any result.
3. **Own vs foreign failures scored apart** — a regression in this repo fails the run; a peer's divergence is reported but does not.
4. **An under-powered run is a failure** — `get`/`revisions` need a resource to read, so the scope is seeded through the server and a failed seed fails the run.

Environment: `BDP_PG` (postgres connection), `BDP_SPEC_REMOTE` (spec repo; default
`gastownhall/bdp`), `BDP_CROSSCHECK_PEERS` (foreign scopes to check), `BDP_CROSSCHECK_OUT` (report
directory), `CARGO_BIN`. Exit `0` = own checks pass, `1` = an own check failed, `2` = setup error.

## `spec-pin`

The exact spec revision `nightly-crosscheck.sh` validates against — a single commit SHA. Bump it by
hand once the catch-up work against a newer spec revision is done.
