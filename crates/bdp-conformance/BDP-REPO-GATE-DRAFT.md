# BDP-repo conformance gate — concrete draft + coverage measurement (for Lydia's review)

**Author:** connie · **Date:** 2026-11-18 · **Pin:** `gastownhall/bdp` main @`ca298b04` (v0.2.2)
Companion to [[BDP-REPO-GATE-LAYOUT.md]] (architecture) and [[TWO-SUITE-DESIGN.md]] (home decision).
**Status: DRAFT for review — file CONTENTS below are proposed for `gastownhall/bdp` `conformance/`;
nothing authored upstream, nothing pushed.** Cleared by Lydia to draft the core gate.

---

# Part 1 — Measuring conformance coverage of the spec (answering Donna)

Spec coverage isn't line-coverage: there's no execution to instrument. You need a **denominator** (the
spec's conformance obligations) and a **numerator** (which obligations a case actually exercises). The
measure is only as honest as the denominator — so the design hinges on where the denominator comes
from.

## 1. The denominator = extracted FROM the spec (so it can't rot)
`core.lumen` is authored in Lumen with machine-readable markers. **lumendoc emits the obligation
inventory from them** — the same tool, a new `--to surfaces` emitter:

| Obligation kind | Source marker in `core.lumen` | Example id |
|---|---|---|
| **Primitive** | `/// bdp = { kind="primitive", primitive="get" }` | `op/get` |
| **Fault status** | `/// openapi = { … problem = { status=[400,404,406,410] } }` | `op/get/fault/404` |
| **Normative point** | each `/// normative:` line | `Resource#normative/1` |
| **Wire shape** | each `## Type` that crosses the wire + its fields | `type/rel`, `type/ChangeEvent/CallEnter` |
| **Discovery** | `/sys/capabilities` contract | `disco/capabilities` |

Because the inventory is **regenerated every CI run from the spec**, a spec PR that adds or renames a
surface changes the denominator automatically — no hand-maintained checklist to drift.

**One prerequisite to decide (Donna/Lydia):** normative points are positional prose today. To key
coverage to them *durably* (so reordering doesn't scramble the map) each `/// normative:` wants a
**stable id** — the BDP analogue of Lumen's authored `form-id`. Two options: (a) author stable ids on
normative points (small authoring cost, best signal); (b) key by `(decl, ordinal)` and accept churn on
reorder. Primitives/faults/shapes already have stable names, so tier-1 (below) needs no new authoring.

## 2. The numerator = cases declare what they exercise
Each case carries a `covers = ["op/get/fault/404", …]` tag. CI unions them → the **covered set**. A tag
counts only if the case **runs against the reference and asserts** on that behavior (a skipped or
assertion-free case doesn't earn its tag).

## 3. The measure = a SET DIFFERENCE, not a headline %
- **Gate (the teeth):** `uncovered = obligations ∖ covered`. For the gated tier, `uncovered` must be
  **empty** or CI fails. This is "no case ⇒ no merge," per-obligation and binary — far more meaningful
  than one percentage.
- **Dashboard (secondary):** `|covered| / |obligations|` per surface family (reads · writes · changefeed
  · push · discovery · faults). Tracks progress; it is NOT the gate.

## 4. The honest limit — coverage is a FLOOR, not a proof
Coverage says each obligation is *exercised by ≥1 asserting case*. It does **not** prove the case is
correct or exhaustive: a case can "cover" `op/get/fault/404` with one missing-id probe without proving
every 404 path. The strong upgrade is **negative / mutation testing**: does the case go RED when the
reference *violates* the obligation? A suite that fails against a deliberately-broken reference proves
its assertions bite. Expensive, so: start with presence-coverage (floor), add negative cases on the
highest-value obligations over time.

**Negative-testing priority — the spec's teeth (Lydia, 2026-11-18).** These are where a reference can
*silently* violate the spec and only a red-on-violation case catches it, so they get mutation cases
first:
- **UNSAFE-op classification** — a safe op leaves no `CallEnter`/`CallLeave` frame; an unsafe op emits
  both *even when it changes nothing*. (Mutation: a reference that skips frames on an unsafe no-op, or
  emits them for a read, must go red.)
- **Fault model** — a type/validation refusal surfaces as a **fault** (a Problem), never as a domain
  `Outcome` failure. (Mutation: a reference that returns a domain failure where the spec says fault.)
- **Computed revision-transparency** — a computed-only change mints **no Rev**, emits **no ChangeEvent**,
  and is **excluded from the content hash**. (Mutation: a reference that advances the rev / emits an
  event / hashes a computed field.)
- **Referential integrity by reference kind** — a structural `source`/`target` cascades or restricts an
  endpoint's retirement; a soft reference tolerates a retired target and dangles to its tombstone.
  (Mutation: a relationship that outlives a structurally-retired endpoint, or a soft ref that hard-fails.)
- **`transaction` always present on the envelope** — including a read's frame (the OCC snapshot).
  (Mutation: a reference that omits it.)

## 5. Gating tiers (APPROVED — Lydia, 2026-11-18)
1. **Primitives + declared fault statuses** — every `op/*` and `op/*/fault/*` has ≥1 case. Stable names,
   no new authoring → **this is the first green gate; ship it now.**
2. **Normative points** — every `/// normative:` has ≥1 covering case. **Adopt stable IDs, but ALIGN
   the scheme with Lumen `form-id`s** (do not invent a divergent one) — settle the exact scheme with
   Britt/Rachel when tier-2 is built. Key by `(decl, ordinal)` only as a stopgap if tier-2 lands before
   the IDs. Do NOT block tier-1 on this.
3. **Wire shapes/fields** — every wire type round-trips; every field exercised. Finest; later.
Gate tier 1 now, report tiers 2–3, promote as the inventory is trusted.

> **Rulings (Lydia, 2026-11-18):** coverage design APPROVED; `lumendoc --to surfaces` APPROVED (Lydia
> scopes Rachel directly; connie coordinates the surface list with Rachel); stable-IDs as above. Routing:
> standup + cross-repo blockers → **Shelly** (execution desk); spec/design → **Lydia**; surface list →
> **Rachel**. Shelly owns bringing `bdp-ts`'s in-mem server up to spec as the parallel subject.

## Surface list — SETTLED with Rachel (2026-11-18)
- **Capture is already done.** `/// bdp`, `/// openapi`, `/// jsonschema`, `/// normative` are all
  captured in docBlock fields today (bare-key object literals, structured, **zero diagnostics** on real
  `core.lumen`). So `--to surfaces` is a **walk of decls + their docBlock annotations — no parser work.**
- **Tier-1 denominator (whole set):** `op/X` + `op/X/fault/<code>` across all 14 ops. 13 data primitives
  take faults from `openapi.problem.status[]`; **`op/call`** has no `problem`/`success` (async-call
  `responses` map 200/201/202/409) → **ruling: call's fault rows = the ≥400 `responses` codes (today
  `op/call/fault/409`); its 2xx/202 async codes are covered by the `op/call` exercise and become explicit
  obligations only in the later behavioral/normative tier** (async-202 is a normative behavior, not a
  fault status). No special arm in the gate; the emitter just reads the right marker per op.
- **Format:** **JSON-lines** — `{id, kind, decl, span}` per line (reuses the ast-json writer; machine-diff
  against `covers=[...]`).
- **Tier-2 PREREQUISITE (recorded):** bulleted `/// normative` continuation lines (`///   • …`) currently
  drop their bullets from the captured scalar (e.g. `Scope.normative` keeps only the lead line). This must
  be fixed before normative ids/text are load-bearing — a mutation case keyed to a normative point needs
  the full text. Settle with Britt/Rachel alongside the form-id-aligned id scheme. **Not blocking tier-1**
  (tier-1 keys off op/fault names, not normative text).
- **Standup:** Rachel routed the go/priority for building the emitter onto the branch to **Donna** (via
  Shelly's desk). The moment Donna greenlights, tier-1 is a short writer — no parser work, no open
  questions from connie.

---

# Part 2 — Concrete files (the core gate workspace + CI)

### `conformance/Cargo.toml` — one self-contained cargo workspace
```toml
[workspace]
resolver = "2"
members = ["harness", "reference", "coverage-check",
           "vendor/lumen-grammar",            # subtree-pinned lumendoc (serde-only)
           "vendor/bdp-primitives", "vendor/bdp-protocol", "vendor/bdp-inmem", "vendor/bdp-jsonpatch"]

[workspace.package]
version = "0.2.2"          # tracks the pinned spec (ca298b04)
edition = "2021"
```
The vendored `harness` is the `bdp-conformance` library **trimmed to the gate**: it needs only
`bdp-protocol` (RemoteScope). The pg/fs/dolt/terminus backends do NOT come along — they stay in the
cleanroom dev driver. Only `bdp-inmem` is vendored, for the reference.

### `conformance/reference/src/main.rs` — the one green endpoint (`bdp-ref`)
```rust
use bdp_inmem::InMemScope;
use bdp_protocol::Server;
use tokio::net::TcpListener;

#[tokio::main(flavor = "current_thread")]
async fn main() -> std::io::Result<()> {
    let addr = std::env::var("BDP_REF_ADDR").unwrap_or_else(|_| "127.0.0.1:8787".into());
    let listener = TcpListener::bind(&addr).await?;
    let base = format!("http://{}", listener.local_addr()?);
    eprintln!("bdp-ref up: {base}");
    Server::new(InMemScope::new("gate")).with_public_base(base).serve(listener).await
}
```
Deps: `{bdp-inmem, bdp-protocol, tokio}` — all mainstream, no framework/DB/Node. (Server is the
single-resource-core spike today; it grows op-by-op with the cases, per the lockstep.)

### `conformance/harness` — the gate runner (one small addition to `transport.rs`)
```rust
// drives the shared suite against an ALREADY-RUNNING external endpoint
pub async fn run_endpoint(name: &str, url: String, suite: &[Case]) -> SubjectReport {
    match RemoteScope::connect(url).await {
        Ok(remote) => run_direct(name, &remote as &dyn Subject, suite).await, // RemoteScope: Subject
        Err(e)     => errored(name, format!("connect failed: {e:?}")),
    }
}
```
```rust
// conformance/harness/src/bin/gate.rs
#[tokio::main(flavor = "current_thread")]
async fn main() {
    let url = std::env::var("BDP_CONF_ENDPOINT").expect("BDP_CONF_ENDPOINT");
    let mut report = Report::default();
    report.subjects.push(run_endpoint("gate · inmem-http", url, &cases::all()).await);
    report.print();
    assert!(report.is_clean(), "CONFORMANCE GATE FAILED");
}
```

### `.github/workflows/conformance.yml` — one job, mainstream only
```yaml
name: conformance
on: [pull_request, push]
jobs:
  gate:
    runs-on: ubuntu-latest
    steps:
      - uses: actions/checkout@v4            # vendored subtrees included → self-contained
      - uses: dtolnay/rust-toolchain@stable
      - run: cargo build --manifest-path conformance/Cargo.toml
      - name: seam — generated/core.md parity
        run: |
          cargo run --manifest-path conformance/Cargo.toml -p lumendoc -- \
            specs/src/core/core.lumen --to markdown > /tmp/core.md
          diff -u specs/generated/core.md /tmp/core.md
      - name: coverage — obligations ⊆ covered (fail-if-no-coverage)
        run: |
          cargo run --manifest-path conformance/Cargo.toml -p lumendoc -- \
            specs/src/core/core.lumen --to surfaces > conformance/coverage/surfaces.toml
          cargo run --manifest-path conformance/Cargo.toml -p coverage-check
      - name: gate — cases × inmem reference
        run: |
          BDP_REF_ADDR=127.0.0.1:8787 cargo run --manifest-path conformance/Cargo.toml -p bdp-ref &
          sleep 1
          BDP_CONF_ENDPOINT=http://127.0.0.1:8787 \
            cargo run --manifest-path conformance/Cargo.toml -p bdp-conformance --bin gate
```

## Net-new pieces (everything else already exists)
1. **`lumendoc --to surfaces`** — the obligation-inventory emitter (Rachel's tool; a small addition
   beside `--to ast`/markdown). The denominator source.
2. **`coverage-check`** — a ~40-line bin: load `surfaces.toml`, union the cases' `covers` tags, fail on
   a non-empty uncovered set for the gated tier.
3. **`run_endpoint` + `gate` bin** — the thin external-endpoint runner (above).
4. **(spec-authoring, optional)** stable ids on `/// normative:` points for tier-2 coverage.

Everything else — the HTTP Server, InMemScope, RemoteScope, the cases, the Subject/transport machinery,
lumendoc itself — already exists and is pure-Rust/mainstream.
