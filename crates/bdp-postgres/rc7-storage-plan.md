# PostgreSQL reference storage plan

Draft for review against [BDP #991](https://github.com/gastownhall/bdp/issues/991). Keep RC6 fixtures, routing,
wire types and scores fixed. The first experiments use disposable databases and
local test catalogs. This plan authorizes no migration or deployment.

## Corrections to the baseline

The appendix accurately describes the log, scope writer lock and independent
HTTP graph scan. Qualify the following claims for Rust `0a5c0eaa`.

- **Coverage.** Against the `57f0fbef` oracle, the supplemental HTTP exercise
  passed 82/82 on each fresh memory and PostgreSQL service. Four create, GET,
  replay and GET cases per store passed across those two and unversioned
  filesystem. No restart, direct SQL or RC7 coverage follows from these counts.
- **Types.** [Installed Core](../bdp-protocol/src/rc51.rs) retains an unchanged
  type on omission and rejects pinned write authorities. Its automatic lookup
  still refuses reserved package names. [HTTP predicates](../bdp-protocol/src/stdlib/cond.rs)
  use the reflected chain, including for type clauses checked on the locked
  write head. [Direct PostgreSQL](src/lib.rs) still lowers is-a to a path prefix.
  The direct authority columns cannot represent a separate revision. A native
  write can lose that pin. Refuse unrepresentable identity before writing.
- **Graph.** The current edges table holds adjacency. Installed writes recognize
  local relationship shapes. Native writes also infer top-level references
  from JSON. Rewriting an owner replaces its rows across shape changes. A local
  walk stops at foreign targets. Neither projection records every occurrence,
  and endpoint retirement can remove adjacency while a relationship document
  remains visible. [HTTP graph](../bdp-protocol/src/stdlib/standard_ops.rs)
  scans visible documents independently. Test the intersection explicitly.
- **History.** Keep the complete body and metadata authoritative. A tombstone
  preserves history and explicit revival exists. The PostgreSQL Issue sync
  example has its own mutable tables and links. It cannot prove the generic
  provider's ancestry, reference history or provenance behavior.

## First isolated changes, in order

### 1. Resolve type arguments once

Start with a pure Rust resolver and a checked fixture. Its inputs are the
addressed scope, immutable catalog generation, caller-visible installed
bindings and argument form. Each binding supplies the real installed ID,
member kind, binding-relative path and verified defining identity. Keep the
descriptor envelope's Model authority separate from the package it describes.

For the draft, key a qualified type by the verified absolute authority URI and
exact relative member path. Compare the verified spelling without network
access. Freeze the root, includes, resolved imports and normative requirements
together. Reject a conflicting closure under an existing URI atomically.
Retain prior definitions and import locks for historical reads. URI validation
and canonicalization await #991. Require a verified mapping for each legacy
identity including scope and revision. Never infer a URI by discarding either.

| Input | Resolution |
| --- | --- |
| Explicit qualified type | Exact identity only. Refuse a missing or inaccessible declaration. |
| Absolute installed ID | Exact visible binding and type kind only. Never construct an address or shorten a miss. |
| Shorthand where allowed | Compare complete, case-sensitive trailing segments of binding plus member path. Filter visibility first, then deduplicate by defining identity. |
| Omitted type on edit | Keep the stored identity absent an explicit authority edit. Distinguish an allowed explicit null from omission. |
| Informal or media type | Use the explicit informal or media rules. A failed shorthand lookup cannot invent an informal type. |

Zero candidates means unknown. More than one means ambiguous, even if only one
has rows. Suggest only visible paths. Never suffix-match persisted names,
ancestry, operation dispatch, imports, ordinary references or aliases.

**Gate.** Mount one definition twice under acme and team. Both expose
`review/Foo`. Verify `Foo` and `review/Foo` resolve once, while `oo`, `foo`,
an unknown absolute ID and a wrong-kind binding fail. Rebind team to a new
URI. Both visible gives ambiguity. Hiding one restores uniqueness without
leaking its existence. A binding rename changes no revision. A pinned read
and an authorized retry after rebinding keep their original identity.

### 2. Share membership across reads and guards

Build a verified one-parent table and inclusive ancestry closure per generation.
Reject missing parents and cycles. Carry the resolved pair through every
path. Preserve informal exact matches and never infer inheritance from spelling.
Use the same truth table for direct filters, installed list, query, count,
update, delete preview and commit. Resolve before paging. Under the scope
writer lock check generation, current revision and all guards before effects.
On a generation race refuse or revalidate without changing the selected
identity. Preserve replay identity across restart. A stale derived index
must fall back to the authoritative evaluator or refuse.

**Gate.** A non-prefix child matches its parent. An unrelated prefix and a
same-named type at another authority fail. Test negation and revision precedence.
Each supported false guard returns 412 with unchanged current GET, history,
feed and projections. An unsupported guard must be advertised and refused
consistently. Repeat with two writers and compare direct and HTTP results.

### 3. Prove reference extraction before indexing

First scan authoritative bodies using the selected declaration, nested records
and active union arm. Preserve authored references and pins. Resolve omitted or
null scope relative to the owner. Keep URI and foreign scopes distinct.
An id-shaped plain object contributes nothing. Use escaped JSON Pointers,
zero-based list positions and canonical ordering for sets. Keep duplicates.

In a disposable shadow projection use one current row per owner scope, owner
identity and pointer. Record owner revision, target scope, public ID, optional
target revision and nullable verified local key. Index the full target tuple
and local key separately with owner scope and identity. No existence constraint
on targets. Replace all rows by owner in the revision transaction, even for an
empty replacement. Preserve incoming and dangling occurrences on retirement.
Check owner visibility and revision before returning reverse matches. Rebuild
historical views from the requested snapshots.

**Gate.** Compare sorted full tuples after edits, retyping, deletion, failed
writes and a clean rebuild. Include escaped keys, repeated targets, two pins,
a same-ID foreign decoy and a URI. Test inverse sets and bags separately.
Compare indexed traversal to HTTP only for visible relationship edges with
agreed semantics. Catch up a snapshot under the writer barrier before publishing
a generation. On mismatch stay on scans and leave history untouched.

## Later decisions

- Keep public slash IDs stable. Measure text keys plus sparse aliases against
  internal keys plus a scope-unique name table before changing storage. Reserve
  historical names and prevent retargeting. Type shorthand never resolves IDs.
- Test source-owned dependencies as a separate fixture. Compare source revisions,
  mixed acyclic family unions, permitted soft cycles and two-writer rollback.
  Keep generic references independent of scheduling constraints.
- Compare logical results with Dolt and Beads OSS using one corpus. Separate
  unsupported capabilities and unsettled semantics from failures. Pin versus
  current graph views, dangling endpoint display, caller evidence retention
  and Issue and Memory curation remain open. Keep caller evidence distinct
  from authenticated basis and test independent body and metadata edits.
