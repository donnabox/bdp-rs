# bdp-crosscheck

An independent instrument that validates a served BDP scope's read responses against the JSON Schema the spec generates.

## What it is

A small command-line program. Given the base URL of a running BDP scope and the spec's generated `core.schema.json`, it fetches the scope's read surface, validates each response against the schema definition the spec pins for that operation, and prints a report stamped with the coordinate it was measured at (subject label, base URL, and the spec and implementation revisions).

It can be run against a scope this repository serves, or against anyone else's.

## Key design points

- **Independence is the whole point.** The crate depends on no workspace type — not `bdp-primitives`, not `bdp-protocol`, nor any other wire type in this repo. It speaks raw JSON to the server and validates with a third-party JSON Schema validator against the spec's own generated schema. That way the instrument can disagree with the implementation: a check that reused the workspace's idea of the wire could not catch the workspace serving the wrong shape. If a check needs a field, it hand-writes the JSON pointer rather than deserialising into a shared DTO.

- **Checks the envelope, not correctness.** It validates *shape* against a schema. A page carrying the wrong resources, a stale body, or a mis-ordered walk will still pass. It is a conformance floor for the response envelope, not a substitute for the behavioural conformance suite.

- **Loud blind spots.** The run reports its own reach: which operations pin a success schema (computed from the OpenAPI document, not hard-coded), which pin none and so cannot be checked at all, and which are pinned but not driven by this probe because it only exercises the read surface. Any exemptions are printed on every run, including when they stop firing, so a tolerance cannot quietly become permanent.

- **Format assertions on.** JSON Schema `format` keywords are checked, not treated as annotations only, so a declared string format (such as a URI) is actually enforced.

- **Honest about empty scopes.** If `list` finds no resource, `get` and `revisions` have no id to read; this is reported as a skip with a note to seed the scope, never as a pass — a green run over an empty scope has checked almost nothing.

## Role in the workspace

The workspace is organised around the single `BdpScope` trait that every backend implements. Where `bdp-conformance` drives that trait directly and over the wire, `bdp-crosscheck` stands outside it entirely: it checks what a scope actually serves on the wire against the schema the spec generates, from the perspective of a foreign client.

## Usage

```
bdp-crosscheck --base <url> --schema <core.schema.json> \
    [--openapi <core.openapi.json>] [--label <name>] \
    [--spec-rev <sha>] [--my-rev <sha>]
```

- `--base` — the scope's base URL (required).
- `--schema` — path to the generated `core.schema.json` (required).
- `--openapi` — path to the generated `core.openapi.json`; enables the reach report (which operations pin a success schema).
- `--label`, `--spec-rev`, `--my-rev` — stamped into the report so a result records what it was measured against.

Exit code is `0` when no check failed and `1` otherwise (`2` for a usage or input error).
