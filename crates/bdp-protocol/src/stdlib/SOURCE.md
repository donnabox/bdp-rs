# Generated BeadSchema declarations

The proposed package's `stdlib/*` operations (gastownhall/bdp at
`91789a66d6733bd6d9cd85dac7bff139205b062e`), lowered from
`specs/generated/callables/proposed.callables.json` to the member beads `stdlib/reflect` answers,
by `scripts/asdesired-fixture/gen.py`. `scripts/asdesired-fixture/sync.sh <bdp checkout> <commit>`
regenerates `members.json` and `authority.json` alongside the CLI fixtures.
The latter expands Core’s `Authority` alias for the binding’s own `reflect` operation.

The generator follows definitions in the pinned schema bundles. A recursive
edge cites its pinned definition because BeadSchema has no recursive type arm.
An unconstrained value uses inline `{}`. The CLI reads `metadata.lumen.type`
to distinguish a field path from an ordinary string array and to recognize
the connection scope and sort keys. This metadata is a local convention.

All 37 are here; the binding advertises and answers only those in `SERVED` (`mod.rs`), and
`args.rs`'s test checks each served one's parameters against this file.
