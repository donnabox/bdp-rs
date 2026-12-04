# bdp-conformance

The BDP conformance suite and the tool that runs it: point it at a scope, and it checks the scope against the protocol and reports.

## What it is

One framework that is both the **suite** (a library of shared cases plus a harness) and the **tool** (drive any scope through the cases and render a report). Every case is keyed off the sealed nominal resource model and the `BdpScope` trait, so the suite tests a protocol surface rather than any one backend.

The library depends only on `bdp-primitives` (the trait under test) and, optionally, `bdp-protocol` (the wire transport). An external BDP service can be tested by using this library together with a `BdpClient` pointed at its URL.

## Key design points

- **`BdpScope` is the conformance surface.** A *subject under test* is a `BdpScope`; a *transport* turns a backend into a subject:
  - **Direct** — the backend itself (homogeneous trait).
  - **Protocol** — `BdpClient(BdpService::new(backend))`, i.e. the trait exercised over real HTTP.
  - **Mixed** — a composition that crosses the wire more than once (protocol-over-protocol).

  A case is authored once against a `Subject` and never names a transport; the harness runs it under every `(backend × transport)` cell. Agreement across a row is evidence that the trait and the protocol behave identically.

- **The `Subject` facade.** `BdpScope` uses `async fn` in a trait and so is not object-safe. `Subject` is an object-safe mirror with a blanket `impl<S: BdpScope> Subject for S`, letting the harness hold a runtime matrix of heterogeneous subjects (`&dyn Subject`). Its futures are deliberately non-`Send`: every case is driven on a single task, so the trait's non-`Send` futures never need to be `Send`.

- **`not_implemented` vs a real failure.** Each primitive returns `Result<BdpResult<T>, BdpError>`, giving a three-way the harness leans on: `Ok(value)` is success, `Ok(not_implemented)` means the scope declines the op, and `Err(BdpError)` is a real error a case can assert on. A case is **skipped** *before* it runs, decided by advertised capabilities; a `not_implemented` seen *during* an advertised op is a **failure** (advertised implies implemented).

- **Capability gating.** A subject is tested only on what it advertises. Each case declares its requirements (the primitives it needs, plus scope-wide traits such as a versioned revision model or a permanent id model), and the harness records a reported Skip rather than a failure when a requirement is unmet.

- **Composition registers.** The report scores each non-failing row by what it asserted — `exercised`, `refused`, `declined`, `relaxed`, `waived`, or `unprobeable` — so a coordinated retreat (a capability that stops being both advertised and implemented) is visible even when the raw pass total does not move. Waivers are self-expiring claims that a named gap exists: when the gap closes, the waiver fails.

## Role in the workspace

The workspace is organised around the single `BdpScope` trait that every backend implements; that trait is the conformance boundary. This crate is where the shared cases and the harness live, and it is the thing you run to tell whether a given scope conforms.

## Running it

Default run (the in-memory and postgres backends over the Direct transport):

```
cargo test -p bdp-conformance --test inmem_pg -- --nocapture
```

The full transport matrix (adds the filesystem backend and the Protocol / Mixed wire transports) is behind the `full-grid` feature, which pulls in the optional `bdp-protocol` and `bdp-fs` dependencies:

```
cargo test -p bdp-conformance --features full-grid --test conformance -- --nocapture
```

Postgres columns are best-effort: if the database is unreachable they are reported as unavailable rather than failing the run.
