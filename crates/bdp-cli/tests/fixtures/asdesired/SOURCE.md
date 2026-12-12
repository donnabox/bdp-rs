# The asdesired fixtures

Inputs to `tests/project.rs` (donnabox/bdp-rs#51). Regenerate rather than edit.

| file | from | how |
|---|---|---|
| `members.json` | gastownhall/bdp `e6d59012efaada2e75b766e5b74a938dbd8c8d62` (head of gastownhall/bdp#871, open): `specs/generated/callables/{asdesired,issue}.callables.json` and `specs/generated/schema/*.schema.json` | `python3 -I scripts/asdesired-fixture/gen.py <bdp checkout> e6d59012efaada2e75b766e5b74a938dbd8c8d62 crates/bdp-cli/tests/fixtures/asdesired` |
| `cases.jsonl` | donnabox/beads `51f711ec32297123b098f2f3b5f24c6e3866c590` (donnabox/beads#392; QueryExpr nodes kind-tagged): `scripts/stage2-audit/asdesired-cli/cases.jsonl` | copied verbatim |

`members.json` is what `stdlib/reflect` would answer for the asdesired package: whole member
beads, each `extern.cli` hint in the bag bdp-cli §6.1 puts it in. `gen.py`'s docstring lists each
place the generated catalog's layout differs from reflection's.

When #871 lands or moves, regenerate `members.json` from the new commit, take the corpus from the
same asdesired revision, and update this table.
