# Try Memory and Issue on RC7

Build from the repository root. In one terminal, choose a store and leave
the service running. Use an empty directory or a disposable database.

```sh
cargo build --locked -p bdp-cli --bin bdp
target/debug/bdp --scope "rust:fs:$(mktemp -d)" serve --rc7 --bind 127.0.0.1:8787
```

For PostgreSQL, set BDP_PG to the connection string for a database where
the provider can create its tables. Use the following server command instead.

```sh
target/debug/bdp --scope "rust:pg:${BDP_PG:?set BDP_PG first}" serve --rc7 --bind 127.0.0.1:8787
```

In another terminal at the repository root, use a subshell to keep the
connection local to the example. Both stores serve Memory.

```sh
(
  export PATH="$PWD/target/debug:$PATH"
  bdp --scope remote:http://127.0.0.1:8787 remember "Design notes" --key notes --body '**Use Markdown**'
  bdp --scope remote:http://127.0.0.1:8787 show notes
  bdp --scope remote:http://127.0.0.1:8787 memory --help
)
```

PostgreSQL also serves Issue. The draft mounts its commands at the root.

```sh
target/debug/bdp --scope remote:http://127.0.0.1:8787 create --type issue/task \
  --requested-id '{"kind":"exact","value":"demo"}' \
  --body '{"title":"Check layout","description":"Review the **Markdown**."}'
target/debug/bdp --scope remote:http://127.0.0.1:8787 show demo
target/debug/bdp --scope remote:http://127.0.0.1:8787 ready --json
```

A GET without Accept and a default CLI show use the declared title as a
heading and the designated Markdown property as content. Memory uses
`body`, Issue uses `description`. Filesystem Memory stores the title and
envelope in front matter and the Markdown in the file body.

## Draft coverage

The catalog comes from the [RC7 draft](https://github.com/gastownhall/bdp/tree/09735a434b8b27b2ba24a3f703f29b99836d0df1/specs/src/packages).
Run `python3 scripts/common-members.py /path/to/bdp` to regenerate the
checked-in declarations. It extracts this draft's supported members
and CLI hints. It is not a general Lumen compiler.

* PostgreSQL installs 19 Memory operations and 22 Issue operations.
  The filesystem installs 18 Memory operations. Its unversioned store
  cannot return the revision required by forget. Use Core delete there.
* Memory supports supersession, constraint families, references and governance.
  Issue supports dependency edits, direct and inherited blocking, ready work,
  claim, release, heartbeat, reclaim, close, reopen, deferral and metadata CAS.
  Claim leases last one hour and heartbeat renews them. Use an absolute URI
  for `--principal`. This is caller attribution only. Use trusted local clients.
* This implementation leaves molecule advancement, annotation comments,
  labels and tier sweeps out. It refuses force-close. Domain errors currently
  use BDP problems. Summary and context are provider-specific views.
* Use current local links. An owner revision guards the edit. Derived fields
  appear on current reads, while pinned history preserves stored values.
  PostgreSQL serializes edits per scope. Run a single filesystem writer.
  Graph validation loads the visible store in memory, so use small stores.
  Use the installed Calls and Core writes for package enforcement. Legacy
  primitives and bulk import do not enforce these package rules.

Run `python3 scripts/check-common-packages.py` with initdb and pg_ctl on PATH
for the disposable HTTP, CLI, transaction and restart tests.
