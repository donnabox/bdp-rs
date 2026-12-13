# The asdesired fixtures

Inputs to `tests/project.rs` (donnabox/bdp-rs#51). Regenerate rather than edit.

| file | from | how |
|---|---|---|
| `members.json` | gastownhall/bdp `7c978836a9e2273c2752a239aacd606e724d6d85` (head of gastownhall/bdp#871, open): `specs/generated/callables/{asdesired,issue}.callables.json` and `specs/generated/schema/*.schema.json` | `python3 -I scripts/asdesired-fixture/gen.py <bdp checkout> 7c978836a9e2273c2752a239aacd606e724d6d85 crates/bdp-cli/tests/fixtures/asdesired` |
| `cases.jsonl` | donnabox/beads `6db0fe5008d46430bcda44ec123f0fe16cf5b2aa` (donnabox/beads#392, regenerated against #871 @ `dc8c07d6`; its create/update cases predate type dispatch, listed in KNOWN): `scripts/stage2-audit/asdesired-cli/cases.jsonl` | copied verbatim |

`members.json` is what `stdlib/reflect` would answer for the asdesired package: whole member
beads, each `extern.cli` hint in the bag bdp-cli §6.1 puts it in. `gen.py`'s docstring lists each
place the generated catalog's layout differs from reflection's.

The catalog at this commit lacks two things `reflect` would answer, which `gen.py` fills from the
spec and prints as `GAP`: `issue/Issue`'s registrations (`bdp.create`, `bdp.update`) and the issue
subtypes (`issue/Task`, `issue/Bug`, ...), one per `IssueType` word, each refining `issue/Issue`.

`scripts/asdesired-fixture/sync.sh <bdp checkout> <commit> [cases.jsonl]` does all of it and prints
each `GAP` and `DIFF`.

When #871 lands or moves, regenerate `members.json` from the new commit, take the corpus from the
same asdesired revision, and update this table.
