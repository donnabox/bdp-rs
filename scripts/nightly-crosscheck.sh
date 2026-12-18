#!/usr/bin/env bash
# Nightly cross-check: validate this tree's SERVED read responses against the spec's own generated
# JSON Schema, at a PINNED spec revision, and report how far that pin is behind the wire.
#
# This cadence exists to catch a defect no instrument in this repo could see on its own:
# `/sys/capabilities` was served as a bare record rather than a resource, and the server, the
# client and six tests all agreed it was fine because they shared the same wire code. The validator
# is `bdp-crosscheck`, which shares NO wire code with the thing it measures, and a third-party JSON
# Schema implementation does the deciding.
#
# FOUR DESIGN RULES, each from a way this check could lie:
#
#  1. PINNED, not "against main". Measuring against a moving target means a green run says nothing
#     about any particular contract. The pin is `scripts/spec-pin`; it moves only when someone does
#     the catch-up work, by hand, on purpose.
#  2. STALENESS IS AN OUTPUT. The pin→main delta on the wire-bearing paths is reported BEFORE any
#     result. A check that cannot say "I am N commits behind the wire" produces the kind of green
#     that hid the original defect.
#  3. MY failures and FOREIGN failures are scored apart. A regression here must fail the run; a
#     peer's divergence is a finding. If a peer's divergence failed the run nightly, the run would
#     be ignored within a week, which is how a red gate becomes no gate.
#  4. AN UNDER-POWERED RUN IS A FAILURE. `get` and `revisions` need a resource to read, so the
#     scope is seeded THROUGH THE SERVER and a failed seed fails the run. The first draft seeded via
#     a second CLI process: `inmem:` lives in the serving process, so the server stayed empty and
#     the check reported zero failures while silently skipping `get` and `revisions`. Postgres hid
#     it further by passing on leftover rows. That green is exactly what this script exists to stop.
set -uo pipefail

REPO="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
# CD INTO THE REPO. launchd starts a job with cwd `/`, so `cargo build` ran there and died with
# "could not find `Cargo.toml` in `/` or any parent directory" — while the same script run by hand
# worked, because the shell was already in the repo. The first scheduled run is what found
# it; a script verified only from your own shell carries your shell's cwd as an unstated premise.
cd "$REPO" || { echo "FATAL: cannot enter $REPO"; exit 2; }
OUT="${BDP_CROSSCHECK_OUT:-$HOME/.local/state/bdp-crosscheck}"
MIRROR="${BDP_SPEC_MIRROR:-$OUT/spec.git}"
SPEC_REMOTE="${BDP_SPEC_REMOTE:-https://github.com/gastownhall/bdp.git}"
CARGO_BIN="${CARGO_BIN:-$HOME/.rustup/toolchains/stable-aarch64-apple-darwin/bin}"
PATH="$CARGO_BIN:$PATH"
: "${BDP_PG:=host=localhost port=5433 user=postgres password=bdp dbname=bdp}"
export BDP_PG

mkdir -p "$OUT"
STAMP="$(date -u +%Y-%m-%dT%H-%M-%SZ)"
REPORT="$OUT/crosscheck-$STAMP.txt"
exec > >(tee "$REPORT") 2>&1

PIN="$(tr -d '[:space:]' < "$REPO/scripts/spec-pin")"
MY_REV="$(git -C "$REPO" rev-parse --short HEAD)"
MY_BRANCH="$(git -C "$REPO" rev-parse --abbrev-ref HEAD)"
DIRTY="$(git -C "$REPO" status --porcelain=v1 | wc -l | tr -d ' ')"

echo "######## bdp-rs nightly cross-check — $STAMP"
echo "repo      : $REPO"
echo "branch    : $MY_BRANCH @ $MY_REV ($DIRTY uncommitted change(s))"
echo "spec pin  : $PIN"
echo

WIRE_DELTA=""
if [ "${BDP_CROSSCHECK_VENDORED:-0}" = 1 ]; then
  python3 scripts/bdp-vendor.py || exit 2
  SCHEMA="$REPO/third_party/bdp/named/specs/generated/schema/core.schema.json"
  OPENAPI="$REPO/third_party/bdp/named/specs/generated/openapi/core.openapi.json"
  echo "spec main : staleness assessed in nightly only"
else
# --- my own mirror: never fetch in anyone else's working clone ---------------------
if [ ! -d "$MIRROR" ]; then
  echo "[setup] creating the spec mirror at $MIRROR"
  git clone --bare --quiet "$SPEC_REMOTE" "$MIRROR" || { echo "FATAL: cannot clone $SPEC_REMOTE"; exit 2; }
fi
git -C "$MIRROR" fetch --quiet origin '+refs/heads/*:refs/heads/*' \
  || echo "WARN: fetch failed; reporting against the mirror as it stands"

# --- rule 2: staleness first, as an output ---------------------------------------
MAIN="$(git -C "$MIRROR" rev-parse --short main 2>/dev/null || echo UNKNOWN)"
echo "spec main : $MAIN"
WIRE_DELTA=""
if git -C "$MIRROR" cat-file -e "$PIN^{commit}" 2>/dev/null; then
  BEHIND="$(git -C "$MIRROR" rev-list --count "$PIN..main" 2>/dev/null || echo '?')"
  WIRE_DELTA="$(git -C "$MIRROR" diff --name-only "$PIN..main" -- specs/src/core/core.lumen specs/generated/ 2>/dev/null)"
  echo "behind    : $BEHIND commit(s)"
  if [ -n "$WIRE_DELTA" ]; then
    echo
    echo "!!!!!!!! STALE — the WIRE-BEARING paths moved since the pin. A catch-up is owed, and it is"
    echo "!!!!!!!! hand work (adjudication, not a build step). Until the pin moves, everything below"
    echo "!!!!!!!! is measured against $PIN and says NOTHING about main."
    echo "$WIRE_DELTA" | sed 's/^/           /'
  else
    echo "wire      : unchanged between the pin and main (non-wire commits only)"
  fi
else
  echo "!!!!!!!! the pinned revision is not in the mirror — the pin or the remote is wrong"
  exit 2
fi
echo

SCHEMA="$OUT/core.schema.$PIN.json"
git -C "$MIRROR" show "$PIN:specs/generated/schema/core.schema.json" > "$SCHEMA" \
  || { echo "FATAL: no schema at the pin"; exit 2; }
OPENAPI="$OUT/core.openapi.$PIN.json"
git -C "$MIRROR" show "$PIN:specs/generated/openapi/core.openapi.json" > "$OPENAPI" \
  || { echo "FATAL: no openapi at the pin"; exit 2; }
fi
echo "schema    : $SCHEMA ($(wc -c < "$SCHEMA" | tr -d ' ') bytes)"
echo

cargo build --locked --quiet -p bdp-cli -p bdp-crosscheck || { echo "FATAL: build failed"; exit 2; }
BDP="$REPO/target/debug/bdp"
CHECK="$REPO/target/debug/bdp-crosscheck"

MINE_FAILED=0
FOREIGN_FAILED=0

# Seed bodies live in files, so no shell/JSON quoting is nested. `requestedId` is
# `{kind: "exact"|"prefix", value}` and rides the create BODY, not the query string.
seed_body() {           # n  outfile
  cat > "$2" <<JSON
{"requestedId": {"kind": "exact", "value": "xc-$1"},
 "type": "issue/task",
 "body": {"title": "crosscheck $1", "status": "open"}}
JSON
}

run_local() {           # name  store  port
  local name="$1" store="$2" port="$3" tmp pid seeded=0 rc
  tmp="$(mktemp -d)"
  "$BDP" --store "$store" serve --bind "127.0.0.1:$port" >"$tmp/serve.log" 2>&1 &
  pid=$!
  # Wait on the floor answering, not on a sleep.
  curl -sS --retry 40 --retry-all-errors --retry-delay 1 -o /dev/null \
       "http://127.0.0.1:$port/sys/capabilities" 2>/dev/null

  # Rule 4: seeded THROUGH THE SERVER, so it works for every backend including in-process `inmem:`.
  for n in 1 2; do
    seed_body "$n" "$tmp/seed-$n.json"
    code="$(curl -sS -X POST -H 'content-type: application/json' \
      --data-binary "@$tmp/seed-$n.json" -o "$tmp/resp-$n.json" \
      -w '%{http_code}' "http://127.0.0.1:$port/-/create" 2>/dev/null)"
    # 2xx OR 409. What the checks below need is that a READABLE RESOURCE EXISTS, not that a
    # create happened just now — and on a persistent scope with permanent ids (postgres) the
    # second run of this script correctly gets `409 identity-taken` for an id the first run made.
    # Scoring that as a seed failure made postgres the only red subject on a perfectly good run.
    case "$code" in 20*|409) seeded=$((seeded+1));; esac
  done
  if [ "$seeded" -lt 2 ]; then
    echo "  SEED FAILED for $name ($seeded/2 created) — the checks below are UNDER-POWERED, so this"
    echo "  counts as a failure rather than a green run over an empty scope:"
    cat "$tmp"/resp-*.json 2>/dev/null | sed 's/^/    /'
    MINE_FAILED=$((MINE_FAILED+1))
  fi

  # --strict-routes: the bdp-rs `/-/` fence impl has landed (gastownhall/bdp#637), so a route
  # divergence on MY OWN subject is now a regression, not a tracked gap. FOREIGN subjects are left
  # non-strict below — a peer's route divergence stays a finding (rule 3), never a run failure.
  "$CHECK" --base "http://127.0.0.1:$port" --schema "$SCHEMA" \
           --label "$name" --spec-rev "$PIN" --my-rev "$MY_REV" --openapi "$OPENAPI" --strict-routes
  rc=$?
  kill "$pid" 2>/dev/null
  wait "$pid" 2>/dev/null
  rm -rf "$tmp"
  [ "$rc" -ne 0 ] && MINE_FAILED=$((MINE_FAILED+1))
  echo
}

echo "======== MINE — a regression here fails the run ========"
echo
run_local "inmem"     "inmem:"                 18091
run_local "fs"        "fs:$(mktemp -d)/store"  18092
run_local "postgres"  "pg:$BDP_PG"             18093

echo "======== FOREIGN — findings, scored apart (rule 3) ========"
echo
for peer in ${BDP_CROSSCHECK_PEERS:-https://bdp.example.com}; do
  "$CHECK" --base "$peer" --schema "$SCHEMA" --label "$peer (foreign)" --spec-rev "$PIN" --my-rev "n/a" --openapi "$OPENAPI"
  [ $? -ne 0 ] && FOREIGN_FAILED=$((FOREIGN_FAILED+1))
  echo
done

echo "######## SUMMARY"
echo "mine failing    : $MINE_FAILED"
echo "foreign failing : $FOREIGN_FAILED  (reported, does NOT fail this run)"
echo "report          : $REPORT"
if [ -n "$WIRE_DELTA" ]; then
  echo "pin             : STALE — measured against $PIN, not main ($MAIN)"
fi
[ "$MINE_FAILED" -eq 0 ] || exit 1
exit 0
