# RC7 presentation playtest

The opt-in profile targets the GET behavior in gastownhall/bdp #996 and
#999 at 7d72f399. Run these from the repository root.

```sh
cargo build --locked -p bdp-cli --bin bdp
python3 scripts/check-rc7-presentation.py
cargo test --locked -p bdp-protocol --test rc7_presentation
target/debug/bdp serve --store rust:inmem:demo --rc7 --presentation-fixture --bind 127.0.0.1:41871
```

From a second shell in the repository root, try the following.

```sh
export BDP_REMOTE=http://127.0.0.1:41871
target/debug/bdp service --output-format markdown
target/debug/bdp capabilities --output-format markdown
target/debug/bdp types --output-format jsonl
target/debug/bdp operations --output-format markdown
target/debug/bdp show sys/packages/memory/Memory --output-format markdown
curl -sS -H 'Accept:' "$BDP_REMOTE/-/types"
curl -sS -H 'Accept: */*' "$BDP_REMOTE/-/types"
```

The HTTP client explicitly requests JSON for structured reads. The first
curl command suppresses its usual wildcard. A missing Accept header selects
Markdown for discovery and projected bead reads. List retains JSON.
Explicit ties prefer JSON then JSONL where offered then Markdown. Selected
properties form the only input to Markdown after resolving the selectors.
The CLI uses the server's Markdown for direct and projected Show. JSONL
indexes and direct Core list use the HTTP lines format. Projected safe
list, query and search calls retain JSON Reply framing and render result
rows locally. Unsupported combinations fail before mutation.

The HTTP fixture installs presentation selectors from the Memory and Issue
example catalogs. The test script seeds records through addressed Core
create. This disposable in-memory fixture exercises rendering and runs
separately from the domain-specific PostgreSQL playtest. The opt-in server
keeps the existing nine-operation engineering inventory and envelope format.
It does not migrate stored identities or replace the RC6 schema bundle.
The provider supplies caller-visible data and effective selector metadata.
The fixture adapter uses metadata.rc7 for hidden, transient, titleProperty
and bodyProperty. It has no multi-user authorization or package compiler.
For explicit installs the service uses the actual mounted address.

## Reading a split Beads scope

With Beads 5092e27c serving its experimental Core and Stdlib profile,
use these commands from a connected client.

```sh
bdp list --output-format json
bdp reflected core list --limit 2 --output-format json
bdp core list --limit 2 --output-format json
bdp show --target '{"id":"sys/packages/core/list"}' --output-format json
```

The first two use the installed Core list operation. The third requests
the primitive inventory directly. On a split scope it uses GET /-/list
and a resource ID for --cursor. On a legacy scope it uses the enumerate
page and its opaque cursor. Use the installed operation for filtering
on a split scope.

The client offers root shortcuts for safe Core show and list and Stdlib
query, search, graph and count when a revisioned standard binding gives
the command its member name and omits the mount. Explicit mounts, aliases
and existing command groups take precedence. A legacy service requiring
array Call arguments cannot provide named projection. Use bdp core list
for its inventory. The client does not retry with a different Call format.
