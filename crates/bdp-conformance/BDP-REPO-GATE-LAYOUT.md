# BDP-repo conformance gate — layout + CI (proposal for Lydia's review)

**Author:** connie · **Date:** 2026-11-18 · **Pin:** `gastownhall/bdp` main @`ca298b04` (v0.2.2)
**Decision context:** [[TWO-SUITE-DESIGN.md]] "Home & gate decision". This is the draft Lydia asked for
after I weighed in on A (reference endpoint) + lumendoc vendoring. **Status: DRAFT for review — no
files authored in `gastownhall/bdp` yet; nothing pushed.**

**The one-line goal:** a spec PR that changes a wire shape **with no conformance case fails CI and
cannot merge.** The whole gate is one `cargo build` + `cargo test` on mainstream deps — fresh clone,
nothing else installed, always green on `main`.

---

## 1. Directory layout (inside `gastownhall/bdp`)

```
gastownhall/bdp/
  specs/                         # unchanged — the normative source
    src/core/core.lumen          #   the spec (authored IN Lumen)
    generated/core.md            #   lumendoc output (the seam checks this is in sync)
  conformance/                   # ONE cargo workspace = the gate
    Cargo.toml                   #   [workspace] members = harness, reference, vendored crates
    harness/                     #   the wire-level runner (vendored from bdp-conformance)
      cases/                     #   wire-level cases, grouped by surface family
      src/                       #   Subject/transport machinery, over HTTP (RemoteScope)
    reference/                   #   `bdp-serve` bin: Server::new(InMemScope).serve(TcpListener)
    coverage/
      surfaces.toml              #   the surface inventory (generated from core.lumen — see §3)
    vendor/
      lumen-grammar/             #   subtree-pinned lumendoc (donnabox/lumen @05f7622)
      bdp-protocol/              #   subtree-pinned (the HTTP Server + wire)  [see open-q 2]
      bdp-inmem/                 #   subtree-pinned (the reference backend)   [see open-q 2]
      bdp-primitives/            #   subtree-pinned (the BdpScope trait)      [see open-q 2]
  .github/workflows/
    conformance.yml              #   the gate (one job; see §4)
```

Rationale: everything the gate needs is **in-tree and pure Rust** — no crates.io-vs-vendor debate for
the impl crates, no Node, no DB, no native toolchain. `cargo test -p conformance-harness` is the gate.

## 2. The reference endpoint — `bdp-inmem` over HTTP

`reference/` is a ~20-line bin:

```rust
let scope = InMemScope::new("gate");
let listener = TcpListener::bind("127.0.0.1:0").await?;   // or a fixed port for CI
Server::new(scope).with_public_base(base).serve(listener).await
```

Both `bdp-protocol::Server` (framework-free, tokio-only) and `InMemScope` already exist and depend
only on {bytes, serde, serde_json, tokio, uuid}. The harness connects a `RemoteScope` to it and runs
the cases black-box. **Caveat (honest):** `Server` is a single-resource-core spike today
(get/create/put/patch/delete mapped; list/revisions/pull/apply/eval/export/import/call/cancel → 501).
Its wire mapping grows **with** the cases — which is exactly what fail-if-no-coverage enforces from the
other side (a `list` case can't go green until the Server maps `list`). First milestone = the core is
already green; each surface family lands server-mapping + cases together.

## 3. fail-if-no-coverage — the lockstep teeth

The mechanism that makes "no case ⇒ no merge" mechanical, and ties the seam to the gate:

1. **lumendoc emits a surface inventory** from `core.lumen` — every normative wire surface: the
   primitives (`/// bdp = { kind="primitive" }` + their `/// openapi` mappings) and the `/// normative`
   points. Written to `coverage/surfaces.toml` as `{ surface-id → { source span, kind } }`. (This is a
   small addition to lumendoc's existing `--to ast` / markdown projection — same tool, new emitter.)
2. **Each case declares the surface-id(s) it covers** (a tag in the case file / a `#[covers("…")]`).
3. **CI asserts `surfaces ⊆ covered`.** Any surface in the inventory with zero covering case **fails**
   the gate. A spec PR that adds/renames a wire shape regenerates `surfaces.toml`; the new surface is
   uncovered ⇒ red until a case is added. That is the lockstep.
4. **Granularity is a dial** (open-q): gate on primitives + `/// normative` points to start (coarse,
   shippable), tighten to per-field/per-fault later. Start coarse so `main` goes green now.

This also subsumes the **seam**: the same lumendoc run that emits `surfaces.toml` regenerates
`generated/core.md`; CI byte-diffs it against the committed copy (the existing `seam/lumendoc-parity`
check, re-pointed from the Python generator to vendored lumendoc). One tool, three jobs: docs,
coverage inventory, seam parity.

## 4. The gate CI (`.github/workflows/conformance.yml`) — one job

```
steps:
  - checkout                                  # includes vendored subtrees — self-contained
  - cargo build -p bdp-serve -p conformance-harness
  - run reference:  bdp-serve &               # the one green endpoint
  - seam:     lumendoc specs/src/core/core.lumen --to markdown  → diff generated/core.md   (parity)
  - coverage: lumendoc … --to surfaces        → coverage/surfaces.toml; assert surfaces ⊆ covered
  - gate:     cargo test -p conformance-harness -- --endpoint $REF_URL   (cases × reference, all green)
```

No matrix needed for the gate (one endpoint). `bdp-ts` and the cleanroom grid run the **same cases**
as separate, non-gating jobs/repos (parallel subjects / dev driver).

## 5. Open parameters (Donna/Lydia — defaults chosen so the draft stands either way)

- **(Donna's flag)** canonical gate endpoint = Rust `bdp-inmem` (default here) vs TS `bdp-ts`. Rust
  keeps the gate one `cargo build`, no Node in CI; TS stays a parallel subject.
- **(open-q 2)** vendor the **existing** cleanroom crates (bdp-protocol/inmem/primitives) as the
  reference — fast, re-sync on protocol changes (lockstep anyway) — vs author a **purpose-built minimal
  reference** in-repo (decouples the normative gate from cleanroom code). Default: vendor-existing.
- **coverage granularity** (§3.4): primitives + normative points first, tighten later. Default: coarse.
- **lumendoc vendor mechanism:** subtree (default, self-contained) vs submodule (lighter pointer).

## 6. Sequencing (once the above confirm)

1. Stand up `conformance/` workspace + vendor lumendoc (+ the Rust stack) — self-contained, `main` green
   on the single-resource core.
2. lumendoc `--to surfaces` emitter + wire `surfaces.toml`; wire the seam parity + coverage checks.
3. Grow server wire-mapping + cases per surface family (breadth-first), lockstep, cap-gated.
4. `fail-if-no-coverage` flips to blocking once the inventory is trusted.

Lumen grammar suite proceeds in parallel in `donnabox/lumen` (the `rel-structural-vs-nominal` exemplar
already passes there against `syntax.lumen`).
