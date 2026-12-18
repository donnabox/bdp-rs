# scripts

Operational scripts for `bdp-rs`.

## `nightly-crosscheck.sh`

Validates this tree's **served** read responses against the spec's own generated JSON Schema, at a
**pinned** spec revision, and reports how far that pin is behind the wire. It serves each local
backend (`inmem`, `fs`, `postgres`) over HTTP, seeds a resource through the server, then runs
`bdp-crosscheck` — which shares no wire code with the thing it measures — letting a third-party
JSON Schema implementation decide pass/fail.

The probes validate discovery, the capability body, resource pages, and
individual change events. Where the scope offers reflection, the check also
validates the reply, each member envelope and the schema for its declaration.
The route check resolves `changes` from the pinned OpenAPI document.

Four design rules, each guarding a way the check could lie:

1. **Pinned, not "against main"** — measuring against a moving target makes a green run meaningless. The pin is [`spec-pin`](spec-pin); it moves only by deliberate hand work.
2. **Staleness is an output** — the pin→main delta on the wire-bearing paths is reported *before* any result.
3. **Own vs foreign failures scored apart** — a regression in this repo fails the run; a peer's divergence is reported but does not.
4. **An under-powered run is a failure** — `get`/`revisions` need a resource to read, so the scope is seeded through the server and a failed seed fails the run.

Environment: `BDP_PG` (postgres connection), `BDP_SPEC_REMOTE` (spec repo; default
`gastownhall/bdp`), `BDP_CROSSCHECK_PEERS` (foreign scopes to check), `BDP_CROSSCHECK_OUT` (report
directory), `CARGO_BIN`. Exit `0` = own checks pass, `1` = an own check failed, `2` = setup error.

## `spec-pin`

The exact spec revision `nightly-crosscheck.sh` validates against — a single commit SHA. Bump it by
hand once the catch-up work against a newer spec revision is done.

## Vendored conformance

PRs use the checked-in BDP witnesses, schemas and fixtures. The nightly job
also compares the legacy wire pin to upstream main. A PR needs no BDP clone.
The first build still needs Cargo and Python dependencies.

Run from the repository root with Python 3.11, Node 24 and PostgreSQL
server tools on PATH. Use a non-root account. The tests create private
loopback stores and accept no destination URL. Never point a write kit at
a shared database.

```sh
python3 scripts/bdp-vendor.py
cargo build --locked -p bdp-cli --bin bdp
tmp=$(mktemp -d)
python3.11 -m venv "$tmp/venv"
py="$tmp/venv/bin/python"
"$py" -m pip install -r third_party/bdp/spec/conformance/v3/service/requirements.txt
for job in client kit-inmem kit-pg; do
  "$py" scripts/check-vendored.py "$job" --out "$tmp/$job" || exit 1
done
```

Each job requires a new output directory. CI retains the reports for 14 days.
The client runs the upstream strict gate over all 828 cases. Each versioned
store must pass 62 write-kit obligations with exactly 10 inapplicable.
The following contracts have separate roles.

* `spec/` holds V3 witnesses and the RC6 service fixtures from the annotated
  gastownhall/bdp tag `bdp-core-0.2.3-rc6` at `18a819a4`. The embedded service
  checker uses schema source `5ffb4b39`.
* `named/` holds the nine files required by the upstream CLI lock at
  `334454a4`. The Python adapter redirects the witnesses' Git reads to
  those digest-checked bytes. It leaves the case definitions and grading
  functions unchanged.
* `kit/` holds the named read/write kit from upstream
  [PR 966](https://github.com/gastownhall/bdp/pull/966) at `c9a97525`,
  directly atop `334454a4`. The tagged copy incorrectly requires chunking
  when ImportCaps.window is absent. The corrected kit exercises chunking
  only for providers advertising a window. No output is waived locally.

### Verify or refresh the vendor tree

Use a BDP clone containing the tag and both historical commits. Fetch
`refs/pull/966/head` if necessary. Update the explicit constants in
`scripts/bdp-vendor.py` and review case counts when advancing a pin.

```sh
python3 scripts/bdp-vendor.py --write "$BDP_REPO"
python3 scripts/bdp-vendor.py --check "$BDP_REPO"
```

Review the changes to `third_party/bdp/bdp.pin` and the vendored files
together. The lock records byte sizes, SHA-256, Git blob IDs and a digest of
the inventory. The offline check catches added, changed and missing files.
Only the checkout comparison verifies correspondence with upstream.

### RC6 provider and sync jobs

With the split RC6 provider installed, repeat the loop above with
`inmem fs pg`. Each backend runs 23 required discovery, declaration and
read checks plus four keyed body replays. The versioned stores also run
82 identity and mutation checks with exact check and trace inventories.
The archived upstream matrix command requires one historical binary
hash. We invoke its individual exercises on the CI binary and record the
actual digest instead. The independent adapters job covers GitHub Issues
and pull requests on a local double, Markdown, PostgreSQL and sync recovery.
