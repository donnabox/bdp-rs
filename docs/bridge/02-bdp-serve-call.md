# bdp: `bdp serve` dispatches `call` to the scope

**Code:** donnabox/bdp-rs `bridge/integration` · **Depends on:** — (01 to exercise it) · **Unblocks:** hello-world

## Problem

`bdp serve` parses `POST /{opPath}/-/call` and then refuses it unconditionally:
`Route::Call(_) => not_offered("call is not offered by this binding")`
(`crates/bdp-protocol/src/server.rs:187`). A scope that implements `call` is unreachable over HTTP.

## BDP protocol

- [[core.lumen#call]]: sync returns the `Reply`. Status by `Outcome` arm:
  - 200 for `success`, 201 when the operation `creates`;
  - 409 for `failure`;
  - the Problem's status for `fault`.
- A pre-dispatch failure is a bare Problem with no `Outcome`.
- [[core.lumen#Reply]] requires `cause` and `callId`, which the service mints.
- `?mode=async` on a scope advertising `async: false` faults `400 invalid-parameter`
  ([[core.lumen#CallCaps]]).

## Change

1. When the scope advertises `Call`, `Route::Call(opPath)`:
   - parses the body as [[core.lumen#Request]] (malformed → bare `400`);
   - resolves `opPath` to the operation's `ResourceId`;
   - calls `scope.call`;
   - encodes the `Reply` with the status above.
2. Mint `callId`, and `cause` when the request has no `causedBy`.
3. If the scope returns not-implemented, keep today's `not_offered` answer. Scopes without
   `call` behave exactly as before.
4. `Route::Cancel` stays `not_offered`.

## Acceptance

- Against 01's `V0Scope`, `POST /v0/getIssue/-/call` with
  `{"arguments":[{"name":"id","value":"<id>"}],"idempotencyKey":"k1"}` returns 200 and a
  `Reply` whose `outcome.kind` is `success`.
- The `Reply` validates against core's generated JSON Schema.
- `inmem`, `fs` and `pg` scopes still answer `call` with `not_offered`.
