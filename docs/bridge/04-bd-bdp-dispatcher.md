# bd: a BDP dispatcher — send every v0 request as a BDP `call`

**Code:** donnabox/beads `bridge/integration` (off `upstream-main`), smallest possible payload · **Depends on:** 01, 02 (to test) ·
**Unblocks:** 05

## Problem

The `http` backend reaches the network through exactly one place: every operation builds a
`wire.Request{Op, Method, Path, Query, Body, …}` and goes through `Client.dispatch` →
`Client.Do` (`internal/httpclient/wire/client.go:316`). That includes the handshake
(`getContext`). We need a twin of that path that speaks BDP `call`, leaving every role,
encoder, capability check and error sentinel above it untouched.

## BDP protocol

- [[core.lumen#call]], [[core.lumen#Request]] (`idempotencyKey` is required),
  [[core.lumen#Reply]], [[core.lumen#Outcome]].

## Change

1. Add a BDP dispatcher in `internal/httpclient/wire`, selected per client (see 05). For each
   `Request` it sends `POST {base}/v0/<Op>/-/call`.
2. **Arguments are mechanical, driven by the embedded spec** (`internal/httpapi/spec/embed.go`):
   - path params: recover names by matching `Request.Path` against the operation's template;
   - query params: `Request.Query` by name. A param the spec types as an array is always sent
     as an array; any other is sent as a string, exactly as on the v0 wire;
   - body: the top-level members of `Request.Body`'s JSON object.
3. **Idempotency key:** mint one per request, and reuse it when the dispatcher replays a
   replayable request.
4. **Reply to `out`:**
   - `success.value` decodes into the same `apigen` type `out` points to;
   - `failure.error` (a v0 problem verbatim, see 01 step 5) goes through the existing
     `mapProblem` → `sentinelFor` path as a 409;
   - `fault.problem` takes the same path. Use the `v0` extension member when present (see 01's
     open question), so callers' `errors.Is` checks work unchanged;
   - a bare Problem (pre-dispatch) takes the same path.
5. **Unchanged:** `Preflight` and the capability cache. `getContext` is just `call v0/getContext`.
6. **Read memo:** key by operation + arguments, not URL.
7. **Out of scope:** `watchEvents` (streams outside `Do`) refuses locally as unsupported over
   bdp. bd's wire-revision and project-id headers are not sent over `call`; the project pin
   is still checked against `getContext`'s answer.

## Acceptance

- Against the hello-world stack (01 + 02 over a vanilla `bd serve`), the five hello-world
  operations return the same decoded values over `bdp` as over `v0`: `getContext`,
  `queryIssues`, `getIssue`, `getSetting`, `createIssue`.
- A not-found issue surfaces as the same sentinel as over v0.
- `TestV0ClientRequestsAreFrozen` stays green; the v0 path is not touched.
