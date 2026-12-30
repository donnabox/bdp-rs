# Run the operation package

The [operation draft](https://github.com/gastownhall/bdp/blob/63ade99586917dedf9af39ca06947dab9013f307/specs/src/packages/operation/operation.lumen.md) installs five ordinary operations under `sys/packages/operation/`. Opt in per server. The default inventories stay unchanged.

Build once from the bdp-rs root.

```sh
cargo build --locked -p bdp-cli -p bdp-trackers --bin bdp --example tracker
```

Choose one endpoint. Use a disposable directory or database for experiments. The PostgreSQL connection string uses libpq key/value syntax. The GitHub repository example reads public issues and pull requests.

```sh
target/debug/bdp --store "rust:fs:$(mktemp -d)/store" serve --rc6 --operations --bind 127.0.0.1:47401
target/debug/bdp --store "rust:issues:$(mktemp -d)" serve --rc6 --operations --bind 127.0.0.1:47402
target/debug/bdp --store "rust:pg:${BDP_PG:?set a disposable PostgreSQL DSN}" serve --rc6 --operations --bind 127.0.0.1:47403
BDP_OPERATIONS=1 target/debug/examples/tracker github gastownhall/bdp 47404
```

In another terminal, set the URL to the chosen port. The client discovers the commands from that service.

```sh
url=http://127.0.0.1:47401
target/debug/bdp --remote "$url" operation --help
target/debug/bdp --remote "$url" operation eval --expr '{"kind":"literal","value":3}' --json
target/debug/bdp --remote "$url" operation map \
  --items '{"kind":"call","op":{"id":"sys/packages/core/list"},"arguments":{}}' \
  --apply '{"kind":"block","body":{"steps":[],"result":{"kind":"bindingRef","name":"item","path":["id","id"]}}}' --json
```

The last command returns visible resource IDs, including installed descriptors. [Examples for every command](../scripts/operation-examples.json) give the named arguments for POST to `/sys/packages/operation/<member>/-/call`. Wrap them in an `arguments` object and supply a fresh `idempotencyKey` for each logical operation.

## Behavior and boundaries

* A shared Rust interpreter evaluates all three providers. PostgreSQL uses its ordinary backend for reads and writes. There is no SQL fusion in this implementation.
* A block resolves installed local members, validates labels and names before its first effect, then executes in order. Use unqualified local references of the form `{"id":"sys/packages/core/show"}`. Core show preserves revision and selection. The other targets use their normal Call validation and provider permissions. The writable GitHub test fixture accepts the same environment switch and exercises the journal against a loopback API double.
* An expression can call only explicitly pure targets. The root of map's input admits safe calls. Each iteration has its own bindings. An unselected branch never resolves its target.
* A lambda returns a local `sys/lambdas/<uuid>` reference. GET and Call work across connections to the same running server. It never joins discovery or ordinary enumeration. Restart expires it. A durable creation replay returns the original expired ID. The supported signature subset covers named parameters and optional success schemas with any, string, bool, integer, number, literal, array, union and record types. Unsupported schemas fail creation.
* The interpreter limits each computation to 32 nested calls, 10,000 evaluation steps and a 16 MiB intermediate value budget. A serving session holds up to 1,024 lambdas. A failed step stops execution. Earlier writes can remain committed. Reuse the same outer key for retries. Replay durability follows the backend, and the read-only repository server keeps replay state only in memory.
* Pre-dispatch invalid input returns a bare Problem. A runtime error can return HTTP 400 with a fault Outcome. The upstream draft probe at this pin assumes every 400 is bare. The local tests distinguish these shapes.

## Verification

Run `python3 scripts/check-operations.py` with PostgreSQL server tools on PATH. It creates a private socket-only cluster, temporary directories and credential-free GitHub API doubles. A missing provider fails the run. Regenerate the checked-in examples and reflected signatures with `python3 scripts/operation-members.py /path/to/bdp` at the linked spec commit with its build dependencies installed.
