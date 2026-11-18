#!/usr/bin/env bash
# seam/lumendoc-byte-parity — conformance case (PROVISIONAL stand-in oracle).
#
# Asserts: the committed `specs/generated/core.md` is byte-identical to the markdown
# that the lumendoc generator produces from `specs/src/core/core.lumen`. This fills a
# gap the spec repo itself flags — specs/AGENTS.md: "nothing here checks that
# generated/core.md matches core.lumen ... when the two disagree, core.lumen is right."
#
# PROVISIONAL (Lydia ruling #4, 2026-11-18): the oracle is the in-repo Python generator
# `scripts/lumen-to-markdown.py`. When `lumendoc --to markdown-reference` (the Rust tool)
# lands in-repo, RE-POINT the oracle to it and drop this note; the assertion is unchanged.
#
# Pin: gastownhall/bdp @ main 665fd50e (= v0.2.1), now tagged `bdp-0.2.1` (annotated → 665fd50e).
#   The SHA stays the anchor; `bdp-0.2.1` is just a legible handle (`git checkout bdp-0.2.1`).
#   Tag is `bdp-<ver>`, NOT `v*` — gastownhall freezes `refs/tags/v*` org-wide (that namespace is lumen's).
# Anchors the seam surface in TWO-SUITE-DESIGN.md §3 (seam/lumendoc-byte-parity).
#
# Usage:  lumendoc-parity.sh [BDP_REPO] [REF]
#   BDP_REPO  path to a gastownhall/bdp checkout     (default: /Users/dbox/repos/bdp-spec-mat)
#   REF       git ref to read the three inputs at    (default: origin/main)
# Exit: 0 = parity holds (PASS); 1 = drift (FAIL, prints the diff); 2 = harness error.
set -euo pipefail

BDP_REPO="${1:-/Users/dbox/repos/bdp-spec-mat}"
REF="${2:-origin/main}"

CORE_LUMEN="specs/src/core/core.lumen"
GENERATED_MD="specs/generated/core.md"
GENERATOR="scripts/lumen-to-markdown.py"

command -v python3 >/dev/null 2>&1 || { echo "harness: python3 not found" >&2; exit 2; }
[ -d "$BDP_REPO/.git" ] || git -C "$BDP_REPO" rev-parse --git-dir >/dev/null 2>&1 || {
  echo "harness: $BDP_REPO is not a git checkout" >&2; exit 2; }

work="$(mktemp -d)"; trap 'rm -rf "$work"' EXIT
# Read all three inputs AT THE PIN, so the case is reproducible regardless of the
# working tree's current branch (the local checkout is often parked off-main).
git -C "$BDP_REPO" show "$REF:$CORE_LUMEN"   > "$work/core.lumen"   2>/dev/null || { echo "harness: cannot read $REF:$CORE_LUMEN" >&2; exit 2; }
git -C "$BDP_REPO" show "$REF:$GENERATED_MD" > "$work/expected.md"  2>/dev/null || { echo "harness: cannot read $REF:$GENERATED_MD" >&2; exit 2; }
git -C "$BDP_REPO" show "$REF:$GENERATOR"    > "$work/gen.py"       2>/dev/null || { echo "harness: cannot read $REF:$GENERATOR" >&2; exit 2; }

python3 "$work/gen.py" "$work/core.lumen" "$work/actual.md" >/dev/null || { echo "harness: generator failed" >&2; exit 2; }

resolved="$(git -C "$BDP_REPO" rev-parse --short "$REF")"
if diff -u "$work/expected.md" "$work/actual.md" > "$work/diff.txt"; then
  echo "PASS seam/lumendoc-byte-parity @ $REF ($resolved): generated/core.md == lumendoc(core.lumen)  [oracle: $GENERATOR, PROVISIONAL]"
  exit 0
else
  echo "FAIL seam/lumendoc-byte-parity @ $REF ($resolved): generated/core.md DRIFTS from lumendoc(core.lumen)"
  echo "  (committed generated/core.md is stale vs the source; core.lumen is authoritative per specs/AGENTS.md)"
  echo "----- diff: expected (committed generated/core.md) vs actual (regenerated) -----"
  sed -n '1,80p' "$work/diff.txt"
  exit 1
fi
