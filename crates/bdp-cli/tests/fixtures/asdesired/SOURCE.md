# The asdesired fixtures

Inputs to `tests/project.rs` (donnabox/bdp-rs#51). Regenerate rather than edit.

| file | from | how |
|---|---|---|
| `members.json` | gastownhall/bdp `dc8c07d619d33125556c4ceef0fb596115ae8f6a` (head of gastownhall/bdp#871, open): `specs/generated/callables/{asdesired,issue}.callables.json` and `specs/generated/schema/*.schema.json` | `python3 -I scripts/asdesired-fixture/gen.py <bdp checkout> dc8c07d619d33125556c4ceef0fb596115ae8f6a crates/bdp-cli/tests/fixtures/asdesired` |
| `cases.jsonl` | donnabox/beads `6db0fe5008d46430bcda44ec123f0fe16cf5b2aa` (donnabox/beads#392, regenerated against #871 @ `dc8c07d6`): `scripts/stage2-audit/asdesired-cli/cases.jsonl` | copied verbatim |

`members.json` is what `stdlib/reflect` would answer for the asdesired package: whole member
beads, each `extern.cli` hint in the bag bdp-cli §6.1 puts it in. `gen.py`'s docstring lists each
place the generated catalog's layout differs from reflection's.

When #871 lands or moves, regenerate `members.json` from the new commit, take the corpus from the
same asdesired revision, and update this table.
