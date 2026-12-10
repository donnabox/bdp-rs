# bdp: the http client scope (`RemoteScope`) sends `call`

**Code:** donnabox/bdp-rs `bridge/integration` · **Depends on:** 02 (to test end to end) · **Unblocks:** hello-world

## Problem

`bdp call` builds a correct `Request` (`crates/bdp-cli/src/main.rs:1018`). Its own comment
says "UNEXERCISED: no backend in this workspace implements `call`". `RemoteScope`
(`crates/bdp-protocol/src/client.rs:463`) does not override `call`, so after
`bdp connect http://…`, `bdp call` reports not-implemented without sending anything.

## BDP protocol

- [[core.lumen#call]]: `POST /{opPath}/-/call`, body [[core.lumen#Request]], answer
  [[core.lumen#Reply]] (200/201/409/fault status), or a bare Problem before dispatch.

## Change

1. `RemoteScope::call` POSTs the `Request` to `{base}/{opPath}/-/call` and parses the `Reply`.
   - The outcome is read from the body's `kind`, never inferred from the status
     ([[core.lumen#Outcome]] wire encoding).
   - A bare Problem becomes `Err(BdpError)` with its status preserved, so `bdp`'s exit codes
     (3 / 4 / 5) still hold.
2. Send `call` only when discovery advertises `Call`. Otherwise refuse locally, as the client
   does for other unadvertised primitives.

## Acceptance

- `bdp connect http://127.0.0.1:12345`, then `bdp call v0/getIssue --arg id=<id>`, prints the
  issue.
- A missing id prints the `fault` and exits 4.
- `bdp call` against an `inmem` scope served over HTTP still exits 3 (not offered).
