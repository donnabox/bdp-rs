# Local PostgreSQL kernel

This read-only kernel uses an explicitly provisioned dedicated PostgreSQL 17
database, a private Unix socket, and an anonymous loopback listener. It offers
no installed commands or import. The server refuses nonempty application
state. Use an isolated trusted local account and a new database with no other
writers. Provisioning checks for an empty public schema. The operator must
ensure the database and parent directories are dedicated and trusted.

From the repository root, with PostgreSQL 17 tools on PATH, run the following
in a shell where the new database has already been created. Substitute the
canonical absolute path to the owner-only socket directory, port, database
and role. Use single unquoted libpq values, one of each, without credentials.
The local account must be able to connect over the socket.

```sh
set -eu
umask 077
export BDP_HOME="$(mktemp -d)"
export BDP_HOME="$(cd "$BDP_HOME" && pwd -P)"
socket=/path/to/private/socket
port=5432
database=my_new_database
role=my_role
conn="host=$socket port=$port dbname=$database user=$role"
epoch=$(psql -XqAt "$conn" -f crates/bdp-postgres/provision-kernel.sql)
python3 - "$socket" "$port" "$database" "$role" "$epoch" <<'PY'
import json, os, sys
socket, port, database, role, epoch = sys.argv[1:]
with open(os.path.join(os.environ['BDP_HOME'], 'server.json'), 'x') as out:
    json.dump(dict(socket=socket, port=int(port), database=database,
                   role=role, epoch=epoch), out)
PY
bdp --scope "rust:pg:$conn" serve --bind 127.0.0.1:8080
```

For a mounted origin add `--base-url http://127.0.0.1:8080/v-bdp/`.
The advertised origin must match the loopback listener. Use a fixed port with
an explicit base. Reopen with the same manifest and serve command, without
rerunning provisioning. Never derive a replacement manifest from a peer or
from a database presented at startup. Protect the original configuration.

The server reads only `$BDP_HOME/server.json` for this configuration.
An absent file permits the traditional path on legacy databases. The
durable marker blocks legacy migration on a provisioned database even when
the home changes. No connection file is needed by the server.

In a separate shell with an independent client home, run these commands as
separate processes, substituting the actual root or mounted address.

```sh
bdp connect http://127.0.0.1:8080/
bdp scope
bdp types
bdp operations
```

For an isolated process regression, run `cargo build --locked -p bdp-cli`
and `python3 scripts/check-pg-kernel.py target/debug/bdp`. This creates its
own socket-only cluster, checks both mounts, rejected configurations,
reopen and an independent legacy database, then stops and removes the
temporary cluster. It requires a non-root Unix account.

## Optional installed service

This is a different, writable installation. Start with a new private home,
an empty, dedicated database and the socket settings above. Do **not** run
the empty-kernel provisioning script. There is no upgrade or adoption path.
The anonymous listener permits writes and restore by any local caller with
access to its port. Use only on an isolated machine with trusted local users.

Use a trusted checkout of gastownhall/bdp at
`15d327295272aec6c9af82268508e8ab8b2141f8` as `BDP_SOURCE`.
The renderer verifies the combined manifest and all referenced source bytes.
The operator supplies a separately reviewed extension document and its
independent lowercase SHA-256 as `EXTENSION` and `EXTENSION_SHA256`.
The supported subset is one closed record refining model.Bead with string
and integer fields and one exact Model import. No relationship or graph
installation is enabled here.

Run from the repository root with a private working directory for generated
artifacts. The first invocation only renders a candidate for offline review.

```sh
set -eu
umask 077
docs="$BDP_HOME/installation"
python3 scripts/rc811-documents.py "$BDP_SOURCE" "$docs"
cp "$EXTENSION" "$docs/extension.md"
chmod 600 "$docs/"*.md
cargo build --locked -p bdp-cli --example provision
target/debug/examples/provision "$docs" "$EXTENSION_SHA256" > "$BDP_HOME/candidate.json"
```

Obtain an independently reviewed SHA-256 of the complete compact catalog as
`CATALOG_SHA256`. Never accept the service response, database or candidate
file alone as authority. From the same trusted checkout run the following
once. Do not edit the generated SQL. It uses the local schema files and
stages the protected resources with one destination transaction and time.

```sh
target/debug/examples/provision "$docs" "$EXTENSION_SHA256" "$CATALOG_SHA256" > "$BDP_HOME/install.sql"
epoch=$(psql -XqAt "$conn" -f "$BDP_HOME/install.sql")
python3 - "$socket" "$port" "$database" "$role" "$epoch" "$EXTENSION_SHA256" "$CATALOG_SHA256" <<'PY'
import json, os, sys
socket, port, database, role, epoch, extension, catalog = sys.argv[1:]
with open(os.path.join(os.environ['BDP_HOME'], 'server.json'), 'x') as out:
    json.dump(dict(socket=socket, port=int(port), database=database,
                   role=role, epoch=epoch, installation=dict(
                       extensionSha256=extension, catalogSha256=catalog)), out)
PY
bdp --scope "rust:pg:$conn" serve --bind 127.0.0.1:8080
```

The same mount option and reopen rules apply. On failure after committing
the database, isolate it and recover from the original operator inputs.
Removing the installation approval cannot turn it into an empty kernel.

For process regression, supply a valid Create request for the approved
record with an editable field. Each prefix gets its own disposable database.

```sh
python3 scripts/check-pg-installation.py target/debug/bdp target/debug/examples/provision \
  "$docs" "$EXTENSION_SHA256" "$CATALOG_SHA256" "$CREATE_REQUEST"
```
