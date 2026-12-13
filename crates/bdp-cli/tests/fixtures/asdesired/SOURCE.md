# The asdesired fixtures

Inputs to `tests/project.rs` (donnabox/bdp-rs#51). Regenerate rather than edit.

| file | from | how |
|---|---|---|
| `members.json` | gastownhall/bdp `ad90f26d71329f56db12b1a27df4be2bf2a54ae3` (gastownhall/bdp#871, open): `specs/generated/callables/{asdesired,issue}.callables.json` and `specs/generated/schema/*.schema.json` | `python3 -I scripts/asdesired-fixture/gen.py <bdp checkout> ad90f26d71329f56db12b1a27df4be2bf2a54ae3 crates/bdp-cli/tests/fixtures/asdesired` |
| `cases.jsonl` | donnabox/beads `0b2b2451f8f00e6eb6f20e544422704031ed0ce8` (built against #871 @ `d7dfb716`, 93 cases; kebab type paths): `scripts/stage2-audit/asdesired-cli/cases.jsonl` | copied verbatim |

`members.json` is what `stdlib/reflect` would answer for the asdesired package: whole member
beads, each `extern.cli` hint in the bag bdp-cli §6.1 puts it in. `gen.py`'s docstring lists each
place the generated catalog's layout differs from reflection's.

The catalog at this commit lacks two things `reflect` would answer, which `gen.py` fills from the
spec and prints as `GAP`: `issue/Issue`'s registrations (`bdp.create`, `bdp.update`) and the issue
subtypes (declared `issue/Task`, `issue/Bug`, ...), one per `IssueType` word, each refining
`issue/Issue`. The client keys and sends types as Core §2.1 type paths, each segment kebab-cased
(`issue/task`), whichever form is served; the default type is `issue/task`.

`scripts/asdesired-fixture/sync.sh <bdp checkout> <commit> [cases.jsonl]` does all of it and prints
each `GAP` and `DIFF`.

When #871 lands or moves, regenerate `members.json` from the new commit, take the corpus from the
same asdesired revision, and update this table.
