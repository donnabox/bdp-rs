# `members.json`

The asdesired package's `stdlib/*` operations (gastownhall/bdp#871 at
`ea6b500f1aaca4f3402e92c1433fd04c59c65b2d`), lowered from
`specs/generated/callables/asdesired.callables.json` to the member beads `stdlib/reflect` answers,
by `scripts/asdesired-fixture/gen.py`. `scripts/asdesired-fixture/sync.sh <bdp checkout> <commit>`
regenerates it with the CLI fixtures. Regenerate rather than edit.

All 37 are here; the binding advertises and answers only those in `SERVED` (`mod.rs`), and
`args.rs`'s test checks each served one's parameters against this file.
