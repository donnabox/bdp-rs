# Local Lumen predicates for Stdlib query

The standard CLI accepts the installed JSON QueryExpr input. For Lumen expressions,
run `python3 scripts/build-lumen-client.py /path/to/lumen`. This builds committed
HEAD separately under `target/lumen` using a local copy of the Lumen repository at efa2ed107172e3e6ae986d844f6584845acd9abc.
Run against an HTTP scope advertising the installed Stdlib query operation.

```sh
target/lumen/debug/bdp query --where 'body.status == "open" && body.priority < 3' --limit 5
target/lumen/debug/bdp query --where '"bug" in body.labels'
target/lumen/debug/bdp query --where '!has(body.owner) || body.owner == null'
target/lumen/debug/bdp query --where '{"kind":"cond","condition":{"kind":"has","field":["body","owner"]}}'
```

The CLI resolves the operation before interpreting the flag. This slice
recognizes the URI Stdlib binding with the inline stdlib.QueryExpr schema
from the nine-operation catalog. An object remains explicit JSON. Other
predicate text goes to Rust `lumen_bdp::query::from_source` for both parsing
and translation to QueryExpr. This version accepts `retired` as a root
and rejects `computed` before Call. Static string indexes preserve literal field names,
including dots. Comparisons work in either order. Membership accepts a
literal in a field or a field in a literal array. Boolean structure is
preserved, including negation over a comparison and missing versus null.
There are no implicit Issue filters. Unsupported paths, methods, expressions
or duplicate predicates fail before invocation. Neither the CLI nor the
service needs Python at runtime.

The parser accepts array positions, optional access and computed keys.
QueryExpr has only static field names here. Both `body.items[0].name`
and `body.items.0.name` therefore fail before Call, as do `body?.items?.[0]`
and `body.items[body.key]`. A quoted key such as `body.items["0"].name`
addresses the object property named `0`. A failure in one branch rejects
the entire predicate.

Run `python3 scripts/check-lumen-query.py` with PostgreSQL tools on PATH
for a disposable end-to-end test. It checks the captured Call against
the 18 reference examples, rejects a foreign binding, compares explicit
JSON and Lumen and verifies the selected PostgreSQL result.

## Evaluate the returned rows locally

```sh
target/lumen/debug/bdp query --where 'body.status == "open"' --limit 5 --eval 'count rows' --json
target/lumen/debug/bdp query --where 'body.status == "open"' --select '{"include":["/body/title"]}' --eval 'rows[0].body.title' --json
```

The installed query still requires `--where`. The client parses one optional `--eval` expression before the query POST.
The server applies the query, selection and limit as usual. The client binds
the resulting JSON array to `rows` and prints the expression result. In the
first example the count can be at most five. The second requires at least
one matching row. A local evaluation error stops output without retrying
or fetching more rows. No expression is sent to the service.

Collection projection flattens one array level and preserves duplicates.
Use `unique` for distinct labels. Predicates inside `where`, `any` and `all`
refer to each returned row.

```sh
target/lumen/debug/bdp query --where 'has(body.labels)' --eval 'unique rows.body.labels' --json
target/lumen/debug/bdp query --where 'has(body.priority)' --eval '(rows where body.priority < 3).body.title' --json
target/lumen/debug/bdp query --where 'has(body.status)' --eval 'any rows where body.status == "open"' --json
```
