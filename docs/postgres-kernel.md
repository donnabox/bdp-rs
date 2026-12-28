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
