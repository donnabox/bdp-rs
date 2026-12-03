# Running the postgres playtest lane

`bdp-serve` stands the `bdp-protocol` HTTP `Server` over a `bdp-postgres` `PgScope`, self-migrating
the database on start. One command brings up a BDP server the CLI (or any `RemoteScope` client) can
drive end-to-end.

Spec pin: whole-repo baseline `gastownhall/bdp @ e1a5c7ba`; core-wire `specRevision = 0f6524bc`.

## 1. Postgres

A postgres is expected on `localhost:5433` with role `postgres` / password `bdp`. To bring one up
from scratch (matches the existing `bdp-pg` container):

```bash
docker run -d --name bdp-pg -e POSTGRES_PASSWORD=bdp -p 5433:5432 postgres:16
```

### DB isolation for a playtest run

The default `bdp` database is **shared with the conformance suite and is heavily polluted**
(~500k rows across hundreds of `test-*` scopes). For a clean playtest, use a dedicated database —
`bdp-serve` self-migrates whatever database you point it at:

```bash
docker exec bdp-pg psql -U postgres -c 'create database bdp_playtest'
```

To reset to a known-empty state between runs, drop and recreate `bdp_playtest` (or `truncate
resources, edges, runs`), then restart the server (it re-migrates).

## 2. Server

```bash
cargo run -p bdp-serve --bin bdp-serve
```

Configuration (env, all optional):

| var | default | meaning |
| --- | --- | --- |
| `BDP_SERVE_CONN`  | `host=localhost port=5433 dbname=bdp user=postgres password=bdp` | postgres connection |
| `BDP_SERVE_BIND`  | `127.0.0.1:8787` | listen address |
| `BDP_SERVE_SCOPE` | `bdp` | scope name this server root binds |

Playtest invocation (isolated DB, fixed port):

```bash
BDP_SERVE_CONN='host=localhost port=5433 dbname=bdp_playtest user=postgres password=bdp' \
BDP_SERVE_BIND=127.0.0.1:18080 \
cargo run -p bdp-serve --bin bdp-serve
```

It prints `bdp-serve: ready` once listening.

## 3. Verify it is runnable

```bash
# discovery over HTTP
curl -s http://127.0.0.1:18080/:capabilities

# full create/get/delete round-trip via the real RemoteScope client (no hand-crafted wire)
BDP_SMOKE_ADDR=127.0.0.1:18080 cargo run -p bdp-serve --example smoke
# → SMOKE PASS (RemoteScope -> bdp-serve -> postgres)
```

## HTTP surface — spike limits

The `bdp-protocol` server is a spike. It routes: `create`, `get`, `put`, `patch`, `delete`,
`apply`, `capabilities` (discovery), `resolve-alias`, `revisions`. It does **NOT** map `list` or
`changes` (and `eval`/`import`/`export` are unmapped too) — `PgScope` advertises them in
`capabilities`, but `RemoteScope` intersects them away on connect, so they are not drivable over
HTTP. A client needing `list`/`changes` drives the pg backend directly (`lumen --store pg:…`).
Extending the HTTP routing is `bdp-protocol`'s lane, not this one.
