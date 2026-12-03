# `bdp` CLI — request-field coverage matrix

**What this measures (feedback #6):** every request message × its client-settable fields
(the *denominator*) against what the `bdp` CLI surfaces today (the *numerator*). A field is a
**gap** only if it is **client-settable**; `readonly` / `computed` / service-set /
server-allocated fields are **excluded**, justified from the decl's own modifiers, not guessed.

**Coordinate (stamped so this can be re-measured):**
- **Numerator** — `crates/bdp-cli/src/main.rs`, measured from `bdp <verb> --help` on the binary
  built at `cleanroom-v023 @ 61121f9` (this branch's base). Captured
  `scratchpad/cli-numerator-full.txt`.
- **Core denominator** — `core.openapi.json` (the Appendix-C lowering of `core.lumen`), i.e. the
  wire contract a discovery-driven client would consume. Core profile only.
- **Pack denominator** — `fn`/`command` decls in `specs/src/packs/{issue,stdlib,memory,ops}/*.lumen`
  (bdp-shelly-cli checkout).

---

## Headline

| Surface | Surfaced / client-settable | Note |
|---|---|---|
| **Core primitives + channels** | **45 / ~62 (~73%)** | per-op table below; worst: `pull` 1/4, `export` 3/6, `delete` 2/4 |
| **Pack operations (callables/queries)** | **0 / 62 (0%)** | issue 25 · stdlib 11 · memory 18 · ops 8; 49 carry a `cli.name` intent, none projected |

The Core surface is ~¾ complete with a dozen concrete, nameable gaps. The **dominant** break
(#6's "fundamentally broken") is the **pack surface: 62 operations, zero first-class CLI verbs.**
They are reachable only through the generic `bdp call <op-path> --arg k=v`, which surfaces **no**
per-operation argument names, types, defaults, or discovery — the operator must already know the
wire shape of each op. `~73%` and `0%` are different *kinds* of problem: the first is flags to
add, the second is an absent projection mechanism.

---

## Core primitives — per-op

Legend: ✅ surfaced · ❌ client-settable **gap** · ⬜ excluded (reason) · ⚠ settable-ness
needs a modifier confirmation against the `core.lumen` `Resource` decl.

### `show` → get  — **5/5 ✅ COMPLETE**
revision ✅`--revision` · include ✅ · omit ✅ · expand ✅ · select ✅. (`--output-mode` = presentation, §5.1.)

### `update` → patch — **2/2 guards ✅ + patch body fully surfaced**
If-Match ✅`--if-revision` · precondition ✅`--precondition`. Patch content richly surfaced
(`--set-property`, `--patch`, `--replace-*`, `--unset-*`, `--expect-property/-metadata`). COMPLETE.

### `create` — **5 ✅ / ~6 client-settable**
type ✅ · authority ✅ · body ✅(`--properties`/`--set-property`) · metadata ✅ · requestedId ✅(`--id`)
· **Idempotency-Key ❌** (capability-gated — `caps.core.create.idempotencyKey:false` on inmem, but
the contract carries it) · storageClass ⚠ · ⬜ provenance (service-set — `core.lumen` **refuses it
`400 invalid-parameter` at birth**, per the `--principal` help) · ⬜ createdAt (service-set) ·
⬜ id-echo (server-allocated) · ⬜ retired (lifecycle-set by delete, not at birth).

### `put` — **8 ✅ / ~9 client-settable**
If-Match ✅`--if-revision` · If-None-Match ✅`--if-absent` · precondition ✅ · type ✅ · authority ✅
· body ✅ · metadata ✅ · id ✅(positional) · storageClass ⚠ · ⬜ provenance, createdAt (service-set)
· ⬜ retired (lifecycle).

### `delete` — **2 ✅ / 4 — ❌❌**
If-Match ✅`--if-revision` · precondition ✅ · **cascade ❌** · **dryRun ❌**.
(`--force` is a CLI-local confirm gate; `--if-absent` on delete is extra.)

### `list` — **7 ✅ / 9 — ❌❌**
where ✅ · include ✅ · omit ✅ · expand ✅ · select ✅ · after ✅(`--cursor`) · limit ✅ ·
**sort ❌** · **format ❌**. Also **no page-pump** (#8): `--cursor` is exposed but not *driven*
(no `--all`/`--paginate` to follow the cursor to exhaustion).

### `revisions` — **3 ✅ / 4 — ❌**
select ✅ · after ✅(`--cursor`) · limit ✅ · **format ❌**. (include/omit/expand also present.)
Same missing page-pump.

### `export` — **3 ✅ / 6 — ❌❌❌**
where ✅ · revisions ✅ · limit ✅ · **select ❌** · **after ❌** (no `--cursor` on export) ·
**format ❌**. (`--scope-url` is a CLI-local stamp.)

### `import` — **4 ✅ / 6 — ❌❌**
dedup ✅ · allowStale ✅ · dryRun ✅ · idRoot ✅ · **importId ❌** · **fromOrdinal ❌**
(import resumes internally via `acceptedThrough`, so `fromOrdinal` may be auto-managed — confirm).

### `call` — **5 ✅ / 8 — ❌❌❌**  *(feedback #2)*
operation ✅(positional) · arguments ✅(`--arg`) · mode ✅(`--mode sync|async`, folds "async") ·
idempotencyKey ✅ · provenance.principals ✅(`--principal`, the caller-settable slice) ·
**causedBy ❌** · **calledBy ❌** · **metadata ❌**.
Note: `--arg` is **untyped** — it takes `name=value` with ad-hoc JSON parsing and surfaces none of
the operation's declared parameters. This is the Core-side shadow of the pack gap.

### `pull` — **1 ✅ / 4 — ❌❌❌**  *(channel; worst Core cell)*
limit ✅ · **after ❌** · **from ❌** · **format ❌**. Cannot resume or bound a feed — only "first N".
`changes` has the same shape (`--limit` only). `push` carries its event batch via `--file`
(OpenAPI extracted **0** request fields for push — a denominator hole; the batch schema wasn't
captured and should be re-derived from the producer).

**Not request-field denominators:** `scope` (discovery read), `walk` (graph via `evaluate`),
`apply` (CLI-local batch; `batch` op deferred), `connect`/`serve` (client/service plumbing),
`cancel` (0 body fields; `<REFERENCE>` positional).

---

## Pack operations — 0 / 62

| Pack | `fn` (queries) | `command` (mutations) | total | with `cli.name` | projected |
|---|---:|---:|---:|---:|---:|
| issue | 11 | 14 | 25 | 25 | 0 |
| stdlib | 9 | 2 | 11 | 5 | 0 |
| memory | 12 | 6 | 18 | 19 | 0 |
| ops | 3 | 5 | 8 | 0 | 0 |
| **total** | **35** | **27** | **62** | **49** | **0** |

None of `close`/`claim`/`reopen`/`ready`/`blocked`/`remember`/`recall`/… exists as a verb.
The CLI top level is Core primitives + `connect`/`serve`/`alias`/`call`/`walk` only.

---

## How the gap gets closed — and the blocker (feedback #9 + #11)

Donna's ruling (#9/#11) sets the mechanism: **build the command tree dynamically at `bdp connect`
time from the service's `/sys/operations`** (semantic op descriptors — name/params/types/optional/
default); the CLI derives **presentation by convention defined in `bdp-cli.md`** (no `cli.*` on the
wire, so **no frozen-core-wire change and no Lydia dependency** — #11 resolves what was the crux).

**Unmet service-side prerequisite (confirmed live, not just by grep).** A running cleanroom service
serves **no operation catalog**. Probed `bdp serve --store inmem:` @ `61121f9`:

| path | status |
|---|---|
| `GET /` (ServiceDescriptor) | 200 — links: `serviceDesc→/bdp/openapi`, `serviceMeta→/sys/capabilities`, `changes→/sys/changes` |
| `GET /sys/capabilities` | 200 — per-op capability **flags** (e.g. `create.idempotencyKey:false`), **not** param descriptors |
| **`GET /sys/operations`** | **404 resource-not-found** |
| `GET /sys/types` | 404 |
| `GET /sys/channels` | 404 |
| `GET /bdp/openapi` | 404 ("No static OpenAPI document" — Lydia's 2026-11-27 adjudication) |

`crates/bdp-protocol/src/route.rs` has no `/sys/operations` route (bare `// ---- operations ----`
comment only). So #9 cannot be implemented client-side alone; it needs a **service-side** endpoint
serving semantic op descriptors. **Two dependencies route to Donna/Lydia — not this session's lane:**

1. **Serve `/sys/operations`** (+ likely `/sys/types`, `/sys/channels`) — a bdp-protocol /
   scope-side build. Does not exist today.
2. Even once served, the service only knows **Core** ops until **package loading** exists (it
   doesn't — the issue-pack callables aren't built in `bdp-pack`). So `/sys/operations` would
   advertise Core ops only; the 62 pack verbs stay invisible until pack loading lands. This is the
   same lift as Donna's open "issue-pack behavior" scope call.

**Therefore:** this matrix is the measurement #6 asked for and is architecture-independent (it
states *what* must be covered regardless of *how*). The Core/channel ❌ cells are flags that can be
added now against `bdp-cli.md`. The 0/62 pack surface is blocked on (1) and (2) above.
