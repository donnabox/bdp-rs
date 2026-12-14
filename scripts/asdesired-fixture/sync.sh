#!/usr/bin/env bash
# Track gastownhall/bdp#871: regenerate the reflection fixture at a commit, run the corpus, and
# print what bdp-rs could not project.
#   GAP   something `reflect` would answer that the generated catalog does not carry (gen.py fills it)
#   DIFF  a corpus case where the projected call differs (KNOWN ones are listed in tests/project.rs)
# Usage: sync.sh <bdp checkout> <bdp commit> [<corpus cases.jsonl>]
set -euo pipefail
bdp=$1 commit=$2 cases=${3:-}
here=$(cd "$(dirname "$0")/../.." && pwd)
out=$here/crates/bdp-cli/tests/fixtures/asdesired
git -C "$bdp" fetch -q origin pull/871/head || true
git -C "$bdp" cat-file -e "$commit^{commit}"
python3 -I "$here/scripts/asdesired-fixture/gen.py" "$bdp" "$commit" "$out" "$here/crates/bdp-protocol/src/stdlib"
if [ -n "$cases" ]; then cp "$cases" "$out/cases.jsonl"; fi
cd "$here"
cargo test --locked -p bdp-cli --test project -- --nocapture 2>&1 | grep -E '^(DIFF|KNOWN|test result)|panicked' || true
