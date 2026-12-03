# bdp-jsonpatch

The single shared RFC 6902 (JSON Patch) / RFC 6901 (JSON Pointer) applier used by BDP `update`.

This crate applies JSON Patch documents over `serde_json::Value`, with the JSON Pointer resolution
they need. It supports the full RFC 6902 operation set — `add`, `remove`, `replace`, `move`, `copy`,
and `test` — and adds the representation-aware entry point BDP backends use.

## Key design points

- **Representation-aware entry point.** At the BDP layer a `patch` is a delta over the root-addressed
  representation, so `apply_representation_patch` refuses any operation that addresses outside the four
  patchable roots (`body`, `metadata`, `type`, `authority`) — including the `from` pointer of
  `move` / `copy`, and the whole-document pointer `""` — *before* any operation is applied. The
  read-only envelope (`/id`, `/provenance`, `/createdAt`, the computed `/rev`) is thus enforced in
  one place.
- **Guards "not in the document" is not "writable".** RFC 6902 `add` creates its target, so without
  the root check `add /id` would apply to the scratch document and be silently dropped by a writeback
  that reads only the four roots — while still reporting success. The pre-flight check closes that
  asymmetry so every operation against the envelope faults for the same reason.
- **Raw applier still available.** `apply_patch` is the plain RFC 6902 applier with no notion of a
  read-only envelope. Backends on the BDP representation call `apply_representation_patch` instead; the
  raw form is kept for callers that genuinely want unguarded semantics.
- **All-or-nothing is the caller's job.** The applier mutates in place; callers apply it to a scratch
  clone and commit only on success. A bad operation returns `Err` with a human-readable reason that
  names the offending operation index.

## Role in the workspace

Every storage backend's `patch` routes through this one crate so patch semantics are identical across
backends; divergent per-backend appliers are exactly the class of bug the conformance suite exists to
catch. It is kept separate from `bdp-primitives` deliberately: primitives is the type-only, serde-free
conformance boundary (`RawJson(Bytes)` is opaque), whereas this crate operates on `serde_json::Value`,
i.e. JSON *behavior*. Backends convert `RawJson(Bytes)` to and from `serde_json::Value` at their own
call sites.

Its only dependency is `serde_json`.
