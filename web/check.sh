#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")"
python3 -m http.server 18469 --bind 127.0.0.1 --directory site >target/server.log 2>&1 &
server=$!
trap 'kill "$server" 2>/dev/null || true' EXIT
curl --retry 5 --retry-connrefused --fail -sS http://127.0.0.1:18469/ | grep -q 'Beads Protocol for Rust'
kill -0 "$server"
node test.mjs
