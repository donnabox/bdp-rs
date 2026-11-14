# bdp-terminus — TerminusDB backend feasibility spike

Status: **embedded path worked, no pivot needed.** `get` + `put` + `changes` (the
changefeed, walking the layer chain) implemented with verified round-trips; **5 tests
pass** (`cargo test -p bdp-terminus`), including native time-travel and changefeed
replay. Crate: `crates/bdp-terminus/`, on branch `cleanroom` (shared checkout, not
pushed). Only `crates/bdp-terminus/*` + the `members` line of the root `Cargo.toml` were
touched. (Write return adopts the trimmed pinned-ref trait, commit a328ff3; `changes()`
added per Donna's cross-store changefeed comparison — see the Q2 update below.)

This is the THIRD `BdpScope` backend after postgres (Shelly) and filesystem+git (Lydia).
Its job is to test two things: (a) is `BdpScope` genuinely substrate-agnostic across very
different stores, and (b) does a store with **native versioning + native graph** make
BDP's revisions / changefeed / traversal come "for free"? Short answer to (a): **yes**.
Short answer to (b): **partly, and more cheaply than postgres, but not literally free.**

---

## What was built

- **Embedded**, via the `terminus-store` crate (v0.20.1) — TerminusDB's Rust storage
  layer, a tokio-enabled *immutable layered triple store*. **No server, no Docker, no
  network at runtime.** A directory store on local disk.
- **Mapping (bead ⇒ triples)**, subject = the bead id:
  - `S bdp:category "bead"`, `S bdp:kind "<kind>"`, `S bdp:createdAt "<rfc3339>"` (values)
  - `S bdp:type <typeId>` — a **node** edge to the bead's BeadType
  - `S bdp:properties "<raw json>"`, `S bdp:metadata "<raw json>"` (values — lossless blobs)
  - every top-level ref-property `k:{scope?,"id":T,rev?}` (a **bare** ResourceId, BDP §80 —
    no `{$ref}` wrapper) ⇒ `S prop:k T` — a **node** edge
- **Revisions from layers:** each `put` commits a new immutable layer (child of the
  current head) and advances the graph head. A layer is content-addressed by a `[u32;5]`
  name; we hex-encode that 40-char string as the BDP `Rev`. A pinned-rev `get` resolves
  that exact layer via `store.get_layer_from_id(...)` and reads state *as of* that layer.
- **Tests** (`tests/roundtrip.rs`): lossless put→get; full-state upsert bumps the rev;
  **pinned-rev get time-travels** to the first revision; NotFound on empty graph and on
  absent subject; **persistence across reopen** of the directory.

Design choice worth flagging: properties/metadata are stored *both* as a lossless JSON
blob (source of truth for round-trip) *and* decomposed into `prop:*` node edges. The
blob guarantees fidelity; the edges are the real demonstration that refs become native
graph edges a query can walk. A production backend would likely keep only the edges +
typed literals and reconstruct the JSON, once the Type layer tells us which properties
are refs vs scalars (see Q1).

---

## Q1 — Can BDP's model map onto TerminusDB (beads + ref-property edges as triples/documents)?

**Yes, cleanly, and this is the most natural fit of the three backends.** A bead is a
subject; its scalar properties are literal-valued triples; its ref-properties are
node-valued triples — i.e. **edges in the same graph**. Postgres needs *two* tables
(`resources` + a derived `edges` projection rebuilt per write) to get the same thing;
here the edges and the nodes are the same triples in the same store, so there is **no
derived projection to keep in sync** — the "graph" is not a materialization, it *is* the
storage. That removes an entire class of bug (edge table drifting from the log).

TerminusDB also has a higher-level *document* interface (JSON documents over a schema
graph, `@id`/`@type`). The spike deliberately used the **lower** triple API because it's
the honest test of "does the primitive surface map onto a triple store." The document
layer would map even more directly (a bead ≈ a document) but pulls in TerminusDB's schema
system, which overlaps/collides with BDP's own Type layer — a design question, not a
storage one.

Frictions found:
- **Ref vs scalar detection** — *ruled (§80 + §76).* A ref on the wire is a **bare**
  ResourceId `{scope?, id, rev?}` (§80, Donna: no `{$ref}` wrapper — pg/dolt's bare form is
  canonical; terminus + fs dropped the wrapper). The deeper rule (§76): **the Type, not the
  value shape, is the authority on ref-ness** — a bare `{id}` is indistinguishable from a
  record-with-an-id without the declared schema, and that's fine by design. The spike now
  detects refs with an *interim* structural proxy (object with a string `id`, keys ⊆
  {scope,id,rev}) isolated in one function (`as_bare_ref`), to be swapped for a schema lookup
  post-§76 — a one-place change. This closes the divergence that drove §76 (fs hit the same
  wall independently); the lesson is to **not** re-add a value-level marker to rescue sniffing.
- **Literal typing.** terminus-store has a typed dictionary (`xsd:string`, integer,
  decimal, dateTime, …). The spike stores everything as `xsd:string` (incl. the JSON
  blobs). A real backend would map JSON numbers/bools/dates to native TDB datatypes,
  which is what makes WOQL comparisons (`<`, `>`, range) index-accelerated — a genuine
  upside, but more surface than a spike needs.
- **Scope → graph.** We map `Scope::This` to one named graph (`"bdp"`). Named scopes
  map naturally to named graphs / databases; the spike errors on non-`This` scopes.

Verdict: **substrate-agnosticism holds.** Three backends — relational log+projection,
files+git, immutable triple layers — all satisfy the same `get`/`put` surface with no
trait change. That's real evidence the conformance boundary isn't secretly postgres-shaped.

## Q2 — Does native git-style versioning map to BDP's revision log + `/sys/changes` changefeed? (the key hypothesis)

**This is where TerminusDB earns its place, and it's the strongest result of the spike.**

terminus-store is *built* on the same shape BDP's event-sourcing hand-rolls in postgres:

| BDP concept (postgres impl)                 | terminus-store native                      |
|---------------------------------------------|--------------------------------------------|
| append-only revision log (`resources`)      | immutable **layer stack** (never mutated)  |
| a `Rev` token (minted uuid/opaque)          | a **layer name** `[u32;5]`, content-addressed |
| `previous_revision` before-image pointer    | the layer's **parent** pointer (built in)  |
| "current = latest rev per (scope,id)"       | the graph **head** pointer                 |
| pinned-rev read / `Erased` tombstones       | `get_layer_from_id` + read that layer      |
| changefeed = the log tailed                 | walk the layer stack (`retrieve_layer_stack_names`) + each layer's **additions/removals** |

Concretely, the spike gets **pinned-rev time-travel for free** — ~5 lines
(`rev_to_layer_name` + `get_layer_from_id`) and an old revision reads back its old state.
That's a feature the fs backend explicitly **deferred** ("history is git's job, rev is
`None`") and that postgres pays for with log scans. Here it's the store's native mode.

**Where it is NOT literally free / open questions:**

1. **Per-id vs per-store history.** A terminus-store *layer* is a commit over the **whole
   graph**, not one bead. BDP's `Rev` is **per-resource** (`ResourceId.rev`). The spike
   papers over this by using the *whole-graph* layer name as a bead's rev — so every
   bead's rev changes on every write to *any* bead. For a per-bead revision identity you
   need either (a) one named graph per bead (absurd at scale), or (b) accept that
   `Rev` = "the store version at which this bead last changed" and derive per-bead history
   by diffing consecutive layers' additions/removals filtered to that subject. (b) is
   workable and is exactly how the changefeed would be built — but it's a **semantic
   decision for Donna/Lydia**: is `Rev` per-resource or per-store-snapshot? The trait's
   doc says `Rev` is "equality only; no order/time," which (b) satisfies.
2. **Changefeed ordinal.** BDP wants a monotonic `Ordinal(u64)` and `ChangeEvent`s. The
   layer stack is linear and ordered (parent chain), so an ordinal falls out of stack
   depth; `triple_additions()` / `triple_removals()` per layer give the create/update/
   delete content. `changes()` is **implementable but not implemented** in this spike —
   it's the obvious next cut and would be dramatically less code than postgres's
   ordinal-scan + content assembly, because the store already stores the deltas.
3. **Provenance.** BDP's `Provenance` (principals, message, inception) has no native home
   in a bare layer — terminus-store layers carry no commit message. The full **TerminusDB
   server** adds commit metadata (author, message, timestamp) on top of terminus-store;
   the embedded crate alone does not. So "revisions free, *provenance* not" — provenance
   would be stored as triples in a side graph, or you adopt the server. The spike
   synthesizes empty provenance.

Net: the **mechanism** (immutable history, parent pointers, time-travel, deltas) is
native and genuinely cheaper than re-deriving it in SQL. The **identity/semantics**
(per-bead rev, ordinal, provenance) still need BDP decisions and a thin mapping layer.
The hypothesis "revisions/changefeed come for free" is **substantially true for the
plumbing, not for the policy.**

## Q3 — Traversal (walk-op) and acyclicity in WOQL/graph vs the postgres recursive CTE

**Traversal.** The walk-op is `{relationship:{prop?|family?}, direction, depth}`. In a
triple store this is its *native* query, not a recursive join over a side table:
- Our ref edges are `S prop:k T`. A forward depth-1 walk of `prop:owner` from `S` is
  "objects of triples `(S, prop:owner, ?)`" — `triples_sp` at the storage layer, or in
  WOQL `t(S, "prop:owner", X)`.
- Reverse is symmetric: `triples_o` / `t(?, prop:owner, S)` — postgres needs the dedicated
  `edges_reverse` index to make this not-a-scan; here both directions are indexed natively.
- Bounded depth-`d` is WOQL's `path/2` with a pattern like `(prop:owner){1,d}` (WOQL has a
  **native path operator** with regex-style repetition and min/max bounds). Postgres does
  this with a `WITH RECURSIVE` CTE that pivots from/to by direction and stops at depth —
  more code, and the depth bound is a hand-written guard.
- `family` (the query/constraint boundary) in the postgres design is a column on `edges`;
  here it'd be a predicate-naming convention or a `rdf:type` on a reified edge. The spike
  uses leaf-name-as-family (same guess as fs); a reified-edge or predicate-prefix scheme
  gives family-scoped walks as a predicate filter.

So WOQL expresses the walk-op **more directly and with native depth bounding**; the
postgres recursive CTE is the thing WOQL's `path` operator exists to replace.

**Acyclicity.** Postgres enforces it inside the write transaction: after re-deriving
edges, a recursive CTE checks no cycle was introduced in the `family`, else
`ConstraintViolation::Cycle`. TerminusDB options:
- WOQL can *detect* a cycle (a `path` from `T` back to `S` before adding `S→T`), so the
  check is expressible. **But** TerminusDB's transaction model is optimistic
  (commit-then-validate against a schema), and arbitrary graph-shape constraints like
  "this family of edges is a DAG" are **not** a native schema constraint the way
  `@unique` or cardinality are. So acyclicity would be an **application-level check run in
  the same transaction** (read-back a path query, abort the commit if it closes a cycle) —
  i.e. roughly the same *work* as postgres, just expressed in WOQL path instead of a CTE,
  and riding TerminusDB's layer-commit as the atomic unit. **Not free, but not worse.**
- Uniqueness/cardinality constraints *are* native in TerminusDB's schema (`@unique`,
  `@cardinality`), which postgres does with partial unique indexes — a wash.

Verdict: traversal is a **clear win** for the graph store (native path op vs recursive
CTE); acyclicity is a **wash** (app-level check either way, expressed differently).

## Q4 — Rust integration verdict: `terminus-store` embedded, or HTTP/WOQL server?

**Embedded `terminus-store` is viable and was the path taken — no pivot.** Evidence:
- It compiled on stable 1.97 and built clean (no warnings), pulling a moderate dep tree
  (tokio, rayon, chrono, tar, flate2, regex, futures — all cached-or-fetched fine, ~1–2
  min first build). No C/C++ toolchain, no rocksdb, no system libs.
- The high-level `store` API is small and sufficient for get/put: `open_directory_store`,
  `Store::{create,open,create_base_layer,get_layer_from_id}`,
  `NamedGraph::{head,set_head}`, `StoreLayer::open_write`, builder `add/remove_value_triple
  + commit`, and the `Layer` trait for reads (`subject_id`, `triples_s`,
  `id_triple_to_string`). It's `async`/tokio, which matches the `BdpScope` trait's
  `async fn`s exactly — cleaner than the fs backend (which had to hand-roll a `block_on`).
- It's **maintained** (0.20.1) and is literally the storage engine under the shipping
  TerminusDB server, so it's not an abandoned side-crate.

**But the embedded crate is deliberately low-level — it gives you triples + layers and
nothing else.** Everything above storage lives in the **server** (Rust + SWI-Prolog):
WOQL/Datalog query execution, the `path` operator, the document+schema API, commit
*metadata* (author/message/time), branches, and the diff/rebase machinery. So:

- For **storage, revisions, and time-travel** — the parts BDP wants "for free" — embedded
  is enough and is the right call. `get`/`put`/`changes`/pinned-rev reads all sit on the
  embedded API.
- For **`evaluate` (WOQL queries), the walk-op path operator, and native provenance** —
  you either (a) re-implement traversal yourself over `triples_*` (doable for the bounded
  walk-op; you lose only the Datalog generality), or (b) run the **server** and talk
  WOQL over HTTP. The walk-op specifically is simple enough to hand-roll on the embedded
  API; full `BdpAst`/`LumenAst` → WOQL lowering would want the server.

**Recommendation:** embedded `terminus-store` for the storage/revision spine (it delivers
the Q2 win and is pleasant from Rust), with the server held in reserve for the query/eval
layer if/when `evaluate` needs real WOQL. This is the inverse of the postgres backend,
where storage is the hand-rolled part and the query engine (SQL) is free — here the query
engine is the part you'd reach for the server to get, and storage/history is free.

---

## Surface questions for Shelly (trait) — batched, no edits made to bdp-primitives

1. **Is `Rev` per-resource or per-store-snapshot?** A whole-graph-versioned store (this
   one; also git, loosely) most naturally produces a *store* version, not a per-bead one.
   The trait says `Rev` is equality-only/no-order — which *permits* per-store — but the
   changefeed and `if_rev` guards read like they assume per-bead. A one-line clarification
   in the trait doc would settle how all three backends mint revs. (fs punts to `None`;
   postgres is per-bead; terminus is naturally per-store.)
2. **Ref/family detection without the Type layer** — *ruled.* §80 pins the wire encoding to a
   bare ResourceId `{scope?, id, rev?}` (no `{$ref}`); §76 declares the **Type** the authority
   on ref-ness, not the value shape. Terminus converged: bare detection in one isolated
   function, structural interim → declared-schema lookup post-§76. (Was: both fs and terminus
   independently guessed the `{$ref}` shape — the divergence that drove the ruling.)
3. **Provenance home.** `Provenance` has no natural slot in a bare versioned store; it's
   either side-channel triples/rows or you adopt a server that carries commit metadata.
   Fine as-is, just noting it's the one part of the revision model that is *not* free in a
   native-versioning store.

## Update — `changes()` implemented: the changefeed finding (Donna's ask)

`changes()` now walks the layer chain (`head → parent → … → base`, reversed to commit
order) and turns each layer's per-commit delta into `ChangeEvent`s. `Changes` capability
advertised; test `changefeed_replays_the_layer_chain_in_commit_order` passes (replay
order + ops + cursor/`head`/`limit` windowing + a cross-check that each event's rev
pins to the post-image a `get`-at-that-rev returns). 5 tests total.

**The finding — is the changefeed "free"? Half yes, and the half that's free is the
half that matters.**

- **The log substrate is free.** Postgres's changefeed *query* is shorter than mine (one
  `SELECT … WHERE ordinal > $cursor ORDER BY ordinal`). **But that brevity is bought
  up-front:** postgres had to *design and maintain an explicit append-log* — the
  `resources` table with an `ordinal bigserial` spine, an `op` column written on every
  mutation, and the `resources_changefeed` index — and every write must keep it correct.
  Terminus maintains **none** of that. The immutable layer chain **is** the log; there is
  no append-log table to build, index, or keep consistent with current state. That whole
  slice of the postgres schema simply doesn't exist here, and it's the slice most prone
  to log/projection drift.
- **The semantic read costs a bit more, not less.** Postgres stores *intent* (`op =
  'create'|'update'|'delete'`) on each row, so the read is a column lookup. Terminus
  stores *what triples changed*, not "this was a create of bead X" — so `changes()` must
  **derive** the op from the layer delta (additions/removals) plus a subject-presence
  diff against the parent layer. That's ~15 lines of classification my impl pays that
  postgres doesn't. Fair trade for not maintaining the log.
- **Net (the honest headline for Q2):** "changefeed for free" is **true for the hard,
  expensive part** — the durable, ordered, immutable history that postgres hand-rolls —
  and **false for the easy part** (op classification is a little *more* code here). In a
  system where writes dominate changefeed reads, paying a few lines at read time to avoid
  maintaining an append-log on every write is the better bargain. And terminus throws in
  **free post-image-at-any-revision** (the event's rev pins to a real layer; `get` at
  that rev reconstructs the state) — postgres gets this too, but by storing a full row
  per revision; terminus gets it from the layers it already keeps.
- **What's still not free** (unchanged from the main Q2 answer): **commit metadata.** A
  bare terminus-store layer carries no timestamp/author/message, so `ChangeEvent.at` is
  empty and provenance is synthesized. That's the server's job (it adds commit metadata),
  or a side-channel triple. Revisions free, provenance not.

## Natural next cuts

`create` (server-allocated id) / `patch` / `delete` (tombstone = a removal layer making
the subject net-absent → the changefeed already classifies that as `Delete`; pairs with
native `Erased`) → `apply` (one layer commit = one atomic write-set, acyclicity checked
before `set_head`) → `evaluate` of the bounded walk-op over `triples_*` → typed literals
(map JSON scalars to TDB datatypes for indexed WOQL comparisons) → per-subject changefeed
cursors (today the cursor is layer-granular — fine while one put = one layer = one
subject; multi-subject `apply` layers would want a sub-layer cursor).

## Build / run

```
export PATH="$HOME/.rustup/toolchains/stable-aarch64-apple-darwin/bin:$PATH"
cargo test -p bdp-terminus          # 4 tests, directory stores in tempdirs
```
Deps added to `Cargo.lock`: `terminus-store` 0.20.1 and its tree (tokio, rayon, chrono,
tar, flate2, regex, futures, tempfile, …). No server, no Docker, no network at runtime.
