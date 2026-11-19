# `conformance/` — the BDP wire-level conformance gate (Rust)

**Pin:** gastownhall/bdp main @`ca298b04` (v0.2.2) · **Status:** scaffold, in the cleanroom scratch
worktree — **nothing pushed to gastownhall/bdp yet** (first-author-into-bdp waits on Donna's go).

## What this is

The **lockstep merge gate** for the Beads Protocol (Donna + Lydia, 2026-11-18): a native Rust,
wire-level, black-box conformance suite that runs over HTTP against a single in-memory reference
endpoint. It is its **own cargo workspace** so it drops into gastownhall/bdp as a self-contained
`conformance/` — one `cargo build`, mainstream deps, always green on `main`. A spec PR that changes
a wire shape with no covering case fails CI and cannot merge (`fail-if-no-coverage`).

Design of record: [`../crates/bdp-conformance/BDP-REPO-GATE-LAYOUT.md`](../crates/bdp-conformance/BDP-REPO-GATE-LAYOUT.md)
and `BDP-REPO-GATE-DRAFT.md` beside it. Resume state: `../crates/bdp-conformance/STATE.md`.

## NOT the same as `packages/conformance`

gastownhall/bdp already has `packages/conformance` — the **Sprint-1 TypeScript** suite (catalogs,
fixtures, matrices, http-executor), keyed to the pre-0.2.2 model. This Rust `conformance/` does not
path-collide with it and must not silently shadow it. Per Lydia (2026-11-19): **reuse the mechanism**
(the language-neutral case corpus + the http-executor shape), **re-derive the cases spec-denominated**
from lumendoc surfaces at `ca298b04` — the old catalogs (read/update/history/numeric/owned-wildcard)
are keyed to the old model. Whether the two **coexist / supersede / reuse** is Donna's ruling (open —
see STATE.md "Blocked on Donna").

## Layout

```
conformance/
  Cargo.toml        # the gate workspace (its own [workspace])
  reference/        # `bdp-ref` — the ONE green endpoint: InMemScope served over HTTP
    src/main.rs     #   Server::new(InMemScope).with_public_base(base).serve(listener)
```

In the cleanroom scratch the reference path-deps the sibling `../crates/*`; in gastownhall/bdp those
become subtree-vendored crates under `conformance/vendor/` (lumendoc `lumen-grammar` @`05f7622` too).

## Run the reference locally

```
cargo run -p bdp-ref            # serves at 127.0.0.1:8787 (override with BDP_REF_ADDR)
```

The wire-level harness connects a `RemoteScope` to that address and runs the suite black-box.

## Next (sequencing)

1. **[done]** reference endpoint compiles + serves (pin-agnostic — carries zero spec-pin risk).
2. Gate runner: `RemoteScope::connect($BDP_REF_ADDR)` → run the case suite as a `cargo test`.
3. One-job CI (`conformance.yml`): build, seam parity, coverage check, gate (cases × reference).
4. `fail-if-no-coverage`: denominator from lumendoc `--to surfaces`, numerator from `covers=[…]` tags.

Steps 2–4 author **case content**, which is gated on (a) Donna confirming the pin is stable and
(b) Rachel's lumendoc `--to surfaces` emitter being greenlit as the denominator source — neither
gates this scaffold.
