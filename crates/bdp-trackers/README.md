# Read-only tracker providers

Run either endpoint from the workspace root. Each process serves a single
scope on loopback. Local clients can read everything that connection exposes.

```sh
cargo run --locked -p bdp-trackers --example tracker -- github
cargo run --locked -p bdp-trackers --example tracker -- linear
```

The GitHub example defaults to anonymous reads of `gastownhall/bdp`. Set
`BDP_GITHUB_REPOSITORY` to another public owner/repository. The Linear example
uses `LINEAR_API_KEY` or a `LINEAR_KEY_FILE` pointing to a private file with a
`LINEAR_API_KEY=` entry. Use a read-only key. Set `LINEAR_TEAM` to the team
key, name or UUID (default `BDP`). An optional port follows the provider name.

```sh
bdp --remote http://127.0.0.1:47352 ready -n 5
bdp --remote http://127.0.0.1:47352 dep list 885
bdp --remote http://127.0.0.1:47351 status
bdp --remote http://127.0.0.1:47351 state BDP-1 priority
```

The [GitHub](../../docs/heads/github.lumen.md) and
[Linear](../../docs/heads/linear.lumen.md) packages define the input
signatures. Run `python3 scripts/tracker-members.py` after editing them.
Use `--lumen PATH` to choose the parser and `--check` to verify the generated
files. Run `cargo test --locked -p bdp-trackers --all-targets` for offline tests.

Collection commands can scan all source pages. Dependency walks perform
additional requests for each visited issue and direction. The depth limit is
10 and at most 50 issues can be expanded. Use small depths to conserve API quota.
