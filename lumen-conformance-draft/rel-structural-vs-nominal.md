# Lumen suite — exemplar case: `lumen/rel-structural-vs-nominal`

**Status:** WIRED + PASSING (provisional location). Cleared by Lydia ruling #2 as the ONE `rel` exemplar.
**Pin:** `donnabox/lumen` `docs/spec/syntax.lumen` @ `20901c0`.
**Anchors:** `decl.type.nominal` (`syntax.lumen:943`) + the RELATIONS block (`syntax.lumen:965–984`), specifically the structural-vs-nominal rule at **`syntax.lumen:976–977`**.
**Subject:** the `lumendoc` CLI (`lumendoc <in> --to ast` → ast-1.0 JSON) — repo `lumen-lumendoc`, crate `lumen-grammar`, branch `rachel/lumendoc`. Run: `rel-structural-vs-nominal.sh` (beside this file).

> The runnable harness is `rel-structural-vs-nominal.sh`. It feeds S1/N1 to `lumendoc --to ast`
> and asserts the classification off `declKind` (structural ⟺ `schema`, nominal ⟺ `type`) with a
> clean parse. Provisional home — ports to the conformance repo home once Donna names it.

## What it pins
The single normative distinction (`syntax.lumen:976–977`): a **bare** `<modifiers> rel<F,T>` is
**STRUCTURAL**; `type X is <modifiers> rel<F,T> { <edge-fields> }` mints a **NOMINAL** relType, with
edge data in the trailing record. (Modifiers `acyclic/symmetric/reflexive` and the Kleene endpoint
operators are **HELD** under the `review-todo` at `syntax.lumen:985–986` — this exemplar uses the
plain, modifier-free, non-Kleene forms only.)

## Inputs (modifier-free, so nothing touches the held surface)

**S1 — structural (bare `rel` as a transparent type expression):**
```lumen
schema Edge = rel<Task, Task>
```
Expected: ACCEPTED. Projects as a **structural** declaration (`decl.schema`, transparent) whose type is
the checker-known structural relType `rel<Task, Task>`. It does NOT mint a nominal type.

**N1 — nominal (`type … is … rel … { edge-fields }`):**
```lumen
type Blocks is rel<Task, Task> { note?: string }
```
Expected: ACCEPTED. Projects as a **nominal** type (`decl.type.nominal`) that is a relType, carrying
edge data `note?: string` in the trailing record. Leading-token `type` routes to `decl.type.nominal`.

## Assertions
1. S1 classifies as **structural** (not nominal) — the bare `rel<…>` is transparent.
2. N1 classifies as **nominal** (mints a named relType) and carries the edge-field record.
3. The two are distinguished exactly by the `type … is … { … }` framing, per `syntax.lumen:976–977`
   — same structural-until-named pattern as ordinary types.

## Subject binding — WIRED (`lumendoc --to ast`)
- [x] Subject = the `lumendoc` CLI (Rachel, parser owner). `lumendoc <in> --to ast` → ast-1.0 JSON.
- [x] S1 projects `{kind:declaration, declKind:"schema", name:"Edge"}`, `diagnostics:[]` → **structural**.
- [x] N1 projects `{kind:declaration, declKind:"type", name:"Blocks"}`, `diagnostics:[]` → **nominal**.
- [x] Harness asserts S1=schema, N1=type, both diagnostics-empty, and schema≠type. **PASS.**

### Observations (material for Lydia's #5 + future enrichment)
- **ast-1.0 is a SHALLOW declaration index** — nodes carry `kind/declKind/name/span` only; the `rel`
  signature is NOT echoed. So `declKind` classifies structural/nominal, but the AST cannot itself
  confirm the RHS is a `rel` — the exemplar feeds controlled `rel<…>` inputs. A deeper signature
  projection would let the case assert "this is a relType," not just "this is structural/nominal."
- **lumendoc is a RECOVERING projector, not a strict validator** (Rachel): malformed input tends to
  recover + project rather than hard-fail, so `diagnostics` is thin. Parse-error cases must NOT expect
  hard failures — design them around recovery + projected shape.
- **form-ids are not yet resolved onto declaration nodes** (Rachel): a `/// form-id:` marker projects
  as a sibling `docBlock` node (`{kind:docBlock, declName:"create", fields:{form-id:{text:"…"}}}`)
  keyed by `declName`; the declaration node has no `form-id` field. form-id-CITING cases must correlate
  `docBlock.declName → declaration.name`, and ONLY for explicitly-marked decls (no fallback). This
  exemplar sidesteps it (classification needs no form-id), but it is the #5 reality for later cases.

## Explicitly OUT (held)
- `acyclic` / `symmetric` / `reflexive` prefix modifiers.
- Kleene endpoint operators `-> R / R+ / R* / R#n / <- R`, `cycles(R)`, `graph(R)`.
- Conformance-list IR.
All under `review-todo` (`syntax.lumen:985–986`) — build when it settles.
