# Anonymous RC8 JSON read rehearsal

This opt-in prerequisite for [BDP #1314](https://github.com/gastownhall/bdp/issues/1314)
targets [Protocol §§4.1–4.3 and 4.8](https://github.com/gastownhall/bdp/blob/1c7028fbfde50e91fbf6fc229211ce3976f7cb80/specs/src/protocol.lumen.md#s4).
Use a disposable checkout with Python 3.11 and the pinned Rust toolchain.

```sh
cargo test --locked -p bdp-cli --test cli --test call
cargo build --locked -p bdp-cli
python3.11 scripts/rc8-read.py target/debug/bdp
```

The script prints the tested executable SHA-256, command outcomes, exact observed
request paths and headers relevant to selection, and server responses. It starts
independent standard-library HTTP peers and the Rust service on ephemeral IPv4
loopback ports at both `/` and `/v-bdp/`. It terminates each process and removes
the temporary snapshot. Run without Python optimization so assertions are enabled.

For manual inspection, in a temporary directory write a JSON array of local
unversioned resources with exactly the input fields shown below.

```sh
printf '%s\n' '[{"id":{"id":"a/one"},"type":"Note","body":{"title":"First"}},{"id":{"id":"b/two"},"type":"Note","body":{"title":"Second"}}]' > rows.json
bdp --rc8-read serve rows.json --mount /v-bdp/
```

Copy the printed base URL into BASE in another shell. Use the built binary in both shells.

```sh
bdp --rc8-read --scope "$BASE" scope
bdp --rc8-read --scope "$BASE" show a/one
bdp --rc8-read --scope "$BASE" list --page-size 1
# Copy the complete next URL from the page into NEXT.
bdp --rc8-read --scope "$BASE" page "$NEXT"
```

Stop the foreground service with Ctrl-C. Each invocation selects `0.2.3-rc.8`
at the root and reads mounted capabilities before accessing data. Scope prints
the capabilities document. Page follows one same-mount URL. The client never
retries a denial through a different route. The leading switch bypasses saved
connections and has no effect on ordinary commands.

## Limits

This is a JSON-only transport exercise with an immutable snapshot in memory,
empty type and operation inventories and process-local page positions. Use
trusted small samples only. It checks read shapes and version agreement, with
no general schema-validation claim. Browser negotiation, Markdown, JSONL,
selectors, predicates, installed operations, history, PostgreSQL integration,
authentication, writes and transfer are outside this stage. Do not expose the
fixture as a conforming service. Independent native interoperability still
requires matched peer builds and separate evidence in both directions.
