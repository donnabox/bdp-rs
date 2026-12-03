# bdp-primitives

The runtime-native Rust surface for a BDP **scope**: the `BdpScope` trait and the types it speaks.

This crate defines the read and state-mutation interface a BDP storage backend implements. It is
distinct from the BDP JSON wire representation — it carries real `ResourceId` / `Rev` / `Kind`
types, borrows `&str` on the call side, holds raw JSON zero-copy as `Bytes`, and models the
protocol's sum types as Rust enums. Namespace and well-known-name routing (the `/sys/` scheme,
resolving a channel by name) lives in a layer above this one.

## Key design points

- **One trait, à la carte — not profiles.** `BdpScope` has a single required method, `get`; every
  other primitive defaults to `BdpResult::not_implemented()`, and a scope overrides only what it
  supports. `capabilities()` advertises the supported set and its per-op limits; `scope_capabilities()`
  states the scope-wide traits (revision model, id model) outright, with no implicit default.
- **`rep<T>` — a fixed envelope around a typed body.** A resource splits into a uniform protocol
  envelope (`id`, `authority`, `type`, `body`, `metadata`, `provenance`, `createdAt`, `storageClass`,
  `retired`) and a typed `body: T`. The envelope members are closed, so a domain type contributes
  only `body`, never a new envelope member. `Resource = Rep<RawJson>` is the untyped form a store
  deals in.
- **Root-addressed representation.** The wire is root-addressed: selectors, filters, and patches name
  `/body/status`, `/type`, `/metadata/...` literally. `JsonPatch` deltas address the four mutable
  roots (`/body`, `/metadata`, `/type`, `/authority`); the immutable envelope is read-only.
- **`BdpResult<T>` result envelope.** Keeps the payload `T` clean and parks protocol and scope-specific
  metadata beside it. `value` is `None` for an unsupported primitive or a primitive that legitimately
  yields nothing.
- **Terminal deletion.** On a `Permanent`-id scope a retired id is never reused or revived: `create` /
  `put` over one faults `IdentityTaken`, and an unpinned read of a tombstone faults `Erased` (410),
  distinct from `NotFound` (404). A `Reusable`-id scope frees the id instead — the sanctioned
  relaxation for a store whose id allocation it does not control.
- **Shared validation helpers.** Filter-root validation, snapshot-read parameter rejection,
  selector-advertisement checks, export-projection labelling, and export-stream truncation detection
  live here as functions on the types, so every backend inherits one implementation rather than
  drifting apart.

## Role in the workspace

The workspace is organized around the one `BdpScope` trait defined here: every storage backend
implements it, and the two front ends — the `bdp-cli` command line and the `bdp-protocol` HTTP
server — are facades over it. `bdp-primitives` is the conformance boundary: it is type-only and
serde-free (`RawJson(Bytes)` is opaque, never interpreted), so JSON *behavior* lives in sibling
crates such as `bdp-jsonpatch`.
