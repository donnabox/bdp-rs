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
python3 -I "$here/scripts/asdesired-fixture/gen.py" "$bdp" "$commit" "$out"
if [ -n "$cases" ]; then cp "$cases" "$out/cases.jsonl"; fi
# The stdlib operations bdp serve answers for every scope, as its reflect advertises them.
python3 -I - "$out/members.json" "$here/crates/bdp-protocol/src/stdlib/members.json" <<'PY'
import json, sys
ops = [b for b in json.load(open(sys.argv[1]))
       if b["type"] == "operation" and b["body"]["memberName"].startswith("stdlib/")]
with open(sys.argv[2], "w", encoding="utf-8") as f:
    json.dump(ops, f, indent=1, ensure_ascii=False)
    f.write("\n")
print(f"{len(ops)} stdlib operations -> crates/bdp-protocol/src/stdlib/members.json")
PY
cd "$here"
cargo test --locked -p bdp-cli --test project -- --nocapture 2>&1 | grep -E '^(DIFF|KNOWN|test result)|panicked' || true
