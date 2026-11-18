# Pre-staging: the read-plane streaming break (RECONCILE #4)

Owner: Portia (trait). Status: **STAGED, not applied.** Break nothing until the effectful-plane
cursor/EOS shape is sealed AND Donna gives the formula-seal go. This file is the one-pass plan so
the break lands in a single coordinated pass across all backends the moment both gates clear.

Lane ruling (Shelly, 2026-11-18): hold #4; fold `list`/`changes`/`pull`/`export` into ONE
coordinated read-plane break, sequenced to the sealed cursor/EOS shape. Do not break `pull` in
isolation — it is the dual of the effectful-plane `pull(channel,cursor)->(events,cursor')` and a
standalone `source<T>` now would force a SECOND break across the backends when the seam seals.

## Why these four, and why together

The spec's `source<T>` is a cursor-paged STREAM (jsonl/SSE), never a `Vec`. Four read ops return
a materialized `Vec` today (each already takes a `Page`, so the break buys **live-follow +
backpressure**, not basic paging):

| op | current return (`bdp-primitives/src/lib.rs`) |
|---|---|
| `list`    | `BdpResult<Vec<ResourceId>>`   (L580) |
| `changes` | `BdpResult<Vec<ChangeEvent>>`  (L597) |
| `pull`    | `BdpResult<Vec<RawJson>>`      (L603) — **no backend impl yet (greenfield)** |
| `export`  | `BdpResult<Vec<ExportRecord>>` (L609) |

They share one cursor/page/EOS machine, so they break as one unit or the trait carries two stream
idioms.

## Target shape — PARAMETERIZED on the sealed cursor (do not fix until sealed)

Placeholder names; bind to whatever the effectful plane seals:

```rust
// Base (precise) signature returns the stream; an eager/non-follow backend relaxes via a
// provided default or a capability, NOT by weakening the base (precision principle).
async fn pull(&self, channel: &ResourceId, cursor: Cursor, ...)
    -> Result<BdpResult<Source<RawJson>>, BdpError>;
// Source<T> yields (items, cursor', eos); mirrors the effectful-plane pull(channel,cursor)->(events,cursor')
```

Latent evidence the triple is natural: **`bdp-fs/src/store.rs:527` already returns
`(Vec<ChangeEvent>, Option<Cursor>, bool)`** = `(events, cursor', has_more)`. The fs backend has
the cursor+EOS shape already; the trait boundary is the only place it is flattened to `Vec`.

## Open questions the SEALED shape must answer (then this doc becomes mechanical)

1. **EOS representation** — separate `bool`/`has_more`, a sentinel item, or the effectful-plane
   "closed-signal" (an explicit end event). (Parked seam in Lydia's effectful-plane brief.)
2. **`Source<T>` return vs tuple** — does the base return an async-iterator `Source<T>`, or the
   `(Vec<T>, Cursor', Eos)` triple (one page per call, caller re-invokes)? The triple is a smaller
   break (fs already returns it) and keeps backpressure caller-driven; `Source<T>` is the richer
   live-follow shape. Lydia/Donna seal this.
3. **Cursor opacity** — opaque bytes vs structured; same `Cursor` type across all four ops and the
   effectful-plane channel `pull`, or a read-plane variant.
4. **How eager backends relax** — a provided `collect`-to-Vec default, or a `Streaming` capability
   that unversioned/eager scopes omit.

## One-pass change inventory (apply top-to-bottom when both gates clear)

1. `bdp-primitives/src/lib.rs` — define `Source<T>` + `Cursor`; change the 4 op return types
   (L580/597/603/609). Add the relax default or `Streaming` capability per Q4.
2. Backends (impls found):
   - `bdp-postgres/src/lib.rs` — `export` L693, `list` L772, `changes` L807
   - `bdp-inmem/src/lib.rs` — `list` L853, `changes` L895, `export` L955
   - `bdp-fs/src/lib.rs` — `list` L123, `changes` L180 (wire `store.rs` `(Vec,Cursor,bool)` straight through — smallest diff)
   - `bdp-dolt/src/lib.rs` — `list` L964, `changes` L987
   - `bdp-terminus/src/lib.rs` — `changes` L232
   - `pull`: implement streamed from scratch wherever a backend adopts it (no existing impl to migrate)
3. `bdp-protocol` — `client.rs` `list` L196 (RemoteScope: stop buffering the wire stream into a
   Vec; surface the stream); `server.rs` dispatch for the 4 ops. The wire already streams
   (jsonl/SSE + cursor), so this side gets MORE faithful, not reworked.
4. `bdp-conformance/src/subject.rs` — the `Subject` trait mirrors (`list` L25/L55, `changes`
   L27/L59); update the `BoxFut` returns + `cases/` consumers (`query.rs`, `errors.rs`, `core.rs`).
5. `bdp-cli/src/main.rs` — consume the stream (collect at the CLI edge for display).
6. Tests: `bdp-protocol/tests/roundtrip.rs`, `bdp-fs/tests/scope.rs`, `bdp-dolt/tests/dolt.rs`,
   `bdp-terminus/tests/roundtrip.rs`, `bdp-inmem/src/tests.rs`.
7. Gate: `cargo check --workspace` green, then the conformance suite green, then Shelly integrates.

## Cost of the hold (accepted)

Until this lands, `RemoteScope` materializes each wire stream into a `Vec` — no live-follow /
backpressure over a remote scope. Bounded and harmless at current bring-up scale; it is the only
gap the hold leaves open.

## Gates (both required before applying)

- Effectful-plane cursor/EOS shape **sealed** (Lydia + Donna).
- Donna's explicit **formula-seal go** to Shelly (the hold-line: no trait signature changes, no
  `capabilities()` regen until then). A relayed "spec is pinned/sealed" is NOT the trigger —
  Shelly pings when it is go.
