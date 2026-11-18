# Lumen suite — exemplar case: `lumen/rel-structural-vs-nominal`

**Status:** DRAFT case-spec (provisional location). Cleared by Lydia ruling #2 as the ONE `rel` exemplar.
**Pin:** `donnabox/lumen` `docs/spec/syntax.lumen` @ `20901c0`.
**Anchors:** `decl.type.nominal` (`syntax.lumen:943`) + the RELATIONS block (`syntax.lumen:965–984`), specifically the structural-vs-nominal rule at **`syntax.lumen:976–977`**.
**Subject:** a Lumen front-end exercised through parse + projection (implementation-neutral).

> This case-spec is the designable part of the exemplar — the inputs and the expected classification,
> grounded in `syntax.lumen`. The one piece still blocked is the **subject binding** (which Lumen
> tool parses source and yields a form-id / projection); it is marked TODO below, awaiting a steer.
> Provisional home — ports to the conformance repo home once Donna names it.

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

## Subject binding — TODO (blocked)
- [ ] Identify the canonical Lumen "parse + project form-ids" entry point (no `lumen` CLI on PATH;
      lumen-rs not built / no obvious form-id projection). **Awaiting steer via Shelly.**
- [ ] Wire S1/N1 through it; assert the structural/nominal classification + the `decl.*` form-id.
- [ ] Add a parse-level negative only if the tool distinguishes it cleanly (optional).

## Explicitly OUT (held)
- `acyclic` / `symmetric` / `reflexive` prefix modifiers.
- Kleene endpoint operators `-> R / R+ / R* / R#n / <- R`, `cycles(R)`, `graph(R)`.
- Conformance-list IR.
All under `review-todo` (`syntax.lumen:985–986`) — build when it settles.
