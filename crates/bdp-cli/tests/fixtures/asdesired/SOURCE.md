# The asdesired fixtures

Inputs to `tests/project.rs` (donnabox/bdp-rs#51). Regenerate rather than edit.

| file | from | how |
|---|---|---|
| `members.json` | gastownhall/bdp `334454a4fbece71f7b3c6ec14532acecd91de4b7`: `specs/generated/callables/{proposed,issue}.callables.json` and `specs/generated/schema/*.schema.json` | `python3 -I scripts/asdesired-fixture/gen.py <bdp checkout> 334454a4fbece71f7b3c6ec14532acecd91de4b7 crates/bdp-cli/tests/fixtures/asdesired` |
| `cases.jsonl` | donnabox/beads `0b2b2451f8f00e6eb6f20e544422704031ed0ce8` (built against #871 @ `d7dfb716`, 93 cases; kebab type paths): `scripts/stage2-audit/asdesired-cli/cases.jsonl` | copied verbatim |

`members.json` is what `stdlib/reflect` would answer for the proposed package: whole member
beads, each `extern.cli` hint in the bag bdp-cli §6.1 puts it in. `gen.py`'s docstring lists each
place the generated catalog's layout differs from reflection's.

The generator uses each issue type's declared `refines` parent. The catalog
omits the `issue/Issue` write registrations, so the fixture supplies
`bdp.create` and `bdp.update` and reports that gap during generation.
The test sets `BDP_DEFAULT_TYPE=issue/task`.
The generator also applies the interim parameter-to-property mappings from
asdesired's “How a service answers stdlib” to the two registered writes.
The member IDs include `sys/packages/`. The corpus compares member names
without that prefix to the actual addresses the executable calls.

`scripts/asdesired-fixture/sync.sh <bdp checkout> <commit> [cases.jsonl]` does all of it and prints
each `GAP` and `DIFF`.
