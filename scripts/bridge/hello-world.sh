#!/usr/bin/env bash
# v0 bridge hello world (S7 harness).
#   SERVICE: temp bd workspace -> bd serve (v0) -> bdp serve --store rust:v0:<bd url>
#   CLIENT:  bdp call v0/getIssue; then bd connect --protocol v0 and bdp, bd show, bd create
# Usage: hello-world.sh [BIN_DIR]   (BIN_DIR holds bd and bdp; default: this script's dir)
set -euo pipefail

BIN=${1:-$(cd "$(dirname "$0")" && pwd)}
BD="$BIN/bd"
BDP="$BIN/bdp"
# Other sessions run their own stacks on the usual ports, so pick free ones unless told.
free_port() { python3 -c 'import socket; s=socket.socket(); s.bind(("127.0.0.1",0)); print(s.getsockname()[1])'; }
V0_PORT=${V0_PORT:-$(free_port)}
BDP_PORT=${BDP_PORT:-$(free_port)}

# bd serve refuses workspaces under /tmp ("unsafe location"); $TMPDIR is fine.
TMP_BASE=${TMPDIR:-/var/tmp}
ROOT=$(mktemp -d "${TMP_BASE%/}/v0-bridge-hw.XXXXXX")
PIDS=()
cleanup() {
  for p in "${PIDS[@]:-}"; do kill "$p" 2>/dev/null || true; done
  # The server-mode workspace starts its own dolt sql-server; stop only ours.
  pkill -f "$(basename "$ROOT")/service/.beads" 2>/dev/null || true
  echo "logs and workspaces kept in $ROOT"
}
trap cleanup EXIT

step() { printf '\n=== %s\n' "$*"; }

# Wait for OUR process to listen. Checking only the port would accept someone else's server.
wait_listen() {
  local pid=$1 port=$2 log=$3
  for _ in $(seq 1 150); do
    if ! kill -0 "$pid" 2>/dev/null; then
      echo "server (pid $pid) exited:" >&2
      head -5 "$log" >&2
      return 1
    fi
    lsof -nP -a -p "$pid" -iTCP:"$port" -sTCP:LISTEN >/dev/null 2>&1 && return 0
    sleep 0.2
  done
  echo "pid $pid never listened on $port" >&2
  return 1
}

step "SERVICE: bd init (server mode), seed xx-foo, bd serve on :$V0_PORT"
mkdir -p "$ROOT/service" "$ROOT/client"
cd "$ROOT/service"
# bd serve refuses an embedded-Dolt workspace, so init in server mode.
"$BD" init --prefix xx --server --quiet </dev/null > "$ROOT/bd-init.log" 2>&1 || {
  cat "$ROOT/bd-init.log"
  exit 1
}
"$BD" create "Hello, world" --id xx-foo
"$BD" serve --addr "127.0.0.1:$V0_PORT" > "$ROOT/bd-serve.log" 2>&1 &
PIDS+=($!)
wait_listen "$!" "$V0_PORT" "$ROOT/bd-serve.log"

step "SERVICE: bdp serve --store rust:v0:http://127.0.0.1:$V0_PORT on :$BDP_PORT"
"$BDP" --store "rust:v0:http://127.0.0.1:$V0_PORT" serve --bind "127.0.0.1:$BDP_PORT" \
  > "$ROOT/bdp-serve.log" 2>&1 &
PIDS+=($!)
wait_listen "$!" "$BDP_PORT" "$ROOT/bdp-serve.log"

cd "$ROOT/client"

step "CLIENT (bdp): bdp call v0/getIssue --arg id=xx-foo"
"$BDP" --remote "http://127.0.0.1:$BDP_PORT" call v0/getIssue --arg id=xx-foo

step "CLIENT (bd over v0): bd connect, bd show xx-foo"
"$BD" init --prefix yy --quiet </dev/null > "$ROOT/client-init.log" 2>&1 || true
"$BD" connect "http://127.0.0.1:$V0_PORT" --force
"$BD" show xx-foo

step "CLIENT (bd over bdp): bd connect --protocol bdp, bd show xx-foo"
"$BD" connect "http://127.0.0.1:$BDP_PORT" --protocol bdp --force
"$BD" show xx-foo

step "CLIENT (bd over bdp): bd create \"Hello again\" --id xx-bar, then show it"
"$BD" create "Hello again" --id xx-bar
"$BD" show xx-bar

step "CLIENT (bd over bdp): missing id is a not-found"
if "$BD" show xx-nope; then echo "UNEXPECTED: xx-nope found" >&2; exit 1; fi

step "SERVICE: xx-bar is really in the bd workspace"
cd "$ROOT/service"
"$BD" show xx-bar

step "HELLO WORLD PASSED"
