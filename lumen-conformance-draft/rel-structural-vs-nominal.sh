#!/usr/bin/env bash
# lumen/rel-structural-vs-nominal — Lumen grammar-suite exemplar (the one rel case, Lydia #2).
#
# Pins the structural-vs-nominal rule (syntax.lumen:976-977): a bare `rel<F,T>` is STRUCTURAL;
# `type X is rel<F,T> { <edge-fields> }` mints a NOMINAL relType. Observed through the AST:
# structural ⟺ declKind "schema" (decl.schema), nominal ⟺ declKind "type" (decl.type.nominal).
#
# SUBJECT: the lumendoc CLI (repo lumen-lumendoc, crate lumen-grammar, branch rachel/lumendoc) —
#   `lumendoc <in> --to ast` → ast-1.0 JSON. Parse errors ride top-level `diagnostics: []`.
# Pin: donnabox/lumen syntax.lumen @20901c0. Modifier-free + non-Kleene (held review-todo untouched).
#
# NOTES (material for Lydia's #5 / future enrichment):
#  - ast-1.0 is a SHALLOW declaration index (kind/declKind/name/span) — it does NOT echo the `rel`
#    signature, so declKind classifies structural/nominal but cannot itself confirm the RHS is a rel.
#    The exemplar feeds controlled `rel<…>` inputs; the classification is what the AST exposes.
#  - lumendoc is a RECOVERING projector, not a strict validator (thin diagnostics) — so this case
#    asserts positive classification + empty diagnostics, NOT hard parse-failure of malformed input.
#
# Usage:  rel-structural-vs-nominal.sh [LUMENDOC_BIN]
#   default LUMENDOC_BIN = /Users/dbox/repos/lumen-lumendoc/target/debug/lumendoc
# Exit: 0 = PASS, 1 = FAIL (classification wrong / diagnostics non-empty), 2 = harness error.
set -euo pipefail

LUMENDOC="${1:-/Users/dbox/repos/lumen-lumendoc/target/debug/lumendoc}"
[ -x "$LUMENDOC" ] || { echo "harness: lumendoc not executable at $LUMENDOC (build: cargo build --bin lumendoc in lumen-lumendoc)" >&2; exit 2; }
command -v python3 >/dev/null 2>&1 || { echo "harness: python3 not found" >&2; exit 2; }

work="$(mktemp -d)"; trap 'rm -rf "$work"' EXIT
printf 'schema Edge = rel<Task, Task>\n'                 > "$work/S1.lumen"   # structural
printf 'type Blocks is rel<Task, Task> { note?: string }\n' > "$work/N1.lumen" # nominal

# project one snippet, print "<declKind> <ndiagnostics>"
classify() { "$LUMENDOC" "$1" --to ast | python3 -c '
import json,sys
d=json.load(sys.stdin)
items=[i for i in d.get("items",[]) if i.get("kind")=="declaration"]
if len(items)!=1:
    print("ERR none-or-many-decls"); sys.exit(0)
print(items[0].get("declKind","?"), len(d.get("diagnostics",[])))
'; }

s1="$(classify "$work/S1.lumen")"; n1="$(classify "$work/N1.lumen")"
s1_kind="${s1%% *}"; s1_diag="${s1##* }"
n1_kind="${n1%% *}"; n1_diag="${n1##* }"

ok=1
[ "$s1_kind" = "schema" ] || { echo "FAIL S1 structural: declKind=$s1_kind, expected schema"; ok=0; }
[ "$n1_kind" = "type" ]   || { echo "FAIL N1 nominal:    declKind=$n1_kind, expected type";   ok=0; }
[ "$s1_diag" = "0" ]      || { echo "FAIL S1 parse: $s1_diag diagnostics (expected clean parse)"; ok=0; }
[ "$n1_diag" = "0" ]      || { echo "FAIL N1 parse: $n1_diag diagnostics (expected clean parse)"; ok=0; }
[ "$s1_kind" != "$n1_kind" ] || { echo "FAIL: structural and nominal did not differ (both $s1_kind)"; ok=0; }

if [ "$ok" = "1" ]; then
  echo "PASS lumen/rel-structural-vs-nominal: S1 bare rel → structural (declKind=schema); N1 'type…is…rel…{}' → nominal (declKind=type); both parse clean  [subject: lumendoc --to ast]"
  exit 0
else
  exit 1
fi
