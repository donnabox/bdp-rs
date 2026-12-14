# The asdesired fixtures

Inputs to `tests/project.rs` (donnabox/bdp-rs#51). Regenerate rather than edit.

| file | from | how |
|---|---|---|
| `members.json` | gastownhall/bdp `56a6476572974e484da15b367708825099918485` (gastownhall/bdp#871, open): `specs/generated/callables/{asdesired,issue}.callables.json` and `specs/generated/schema/*.schema.json` | `python3 -I scripts/asdesired-fixture/gen.py <bdp checkout> 56a6476572974e484da15b367708825099918485 crates/bdp-cli/tests/fixtures/asdesired` |
| `cases.jsonl` | donnabox/beads `0b2b2451f8f00e6eb6f20e544422704031ed0ce8` (built against #871 @ `d7dfb716`, 93 cases; kebab type paths): `scripts/stage2-audit/asdesired-cli/cases.jsonl` | copied verbatim |

`members.json` is what `stdlib/reflect` would answer for the asdesired package: whole member
beads, each `extern.cli` hint in the bag bdp-cli §6.1 puts it in. `gen.py`'s docstring lists each
place the generated catalog's layout differs from reflection's.

The catalog at this commit lacks two things `reflect` would answer, which `gen.py` fills from the
spec and prints as `GAP`: `issue/Issue`'s registrations (`bdp.create`, `bdp.update`) and the issue
subtypes (declared `issue/Task`, `issue/Bug`, ...), one per `IssueType` word, each refining
`issue/Issue`. The client keys and sends types as Core §2.1 type paths, each segment kebab-cased
(`issue/task`), whichever form is served. The test sets `BDP_DEFAULT_TYPE=issue/task`.
The generator also applies the interim parameter-to-property mappings from
asdesired's “How a service answers stdlib” to the two registered writes.
The member IDs include `sys/packages/`. The corpus compares member names
without that prefix to the actual addresses the executable calls.

`scripts/asdesired-fixture/sync.sh <bdp checkout> <commit> [cases.jsonl]` does all of it and prints
each `GAP` and `DIFF`.

When #871 lands or moves, regenerate `members.json` from the new commit, take the corpus from the
same asdesired revision, and update this table.
