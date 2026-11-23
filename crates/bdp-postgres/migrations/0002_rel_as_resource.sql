-- BDP v0.2.3 (pin aa439827) — rel-as-resource adjacency + the traversal indexes.
--
-- Under 0.2.3 a relationship is its OWN resource carrying a structural source/target pair in its
-- body. Derived as plain holder ref-properties that produced TWO rows per relationship
-- (dep -> source, dep -> target), so a real source -> target step needed a two-hop join through the
-- edge resource while `walk` only ever took one hop. `edges` now materializes a relationship as ONE
-- row whose tail IS its `source` and whose head IS its `target`, so the single-hop pivot is the
-- relationship step.
--
-- The projection stays transactional: it is rebuilt inside the same transaction as the revision
-- append, so no reader can observe it lagging behind `resources`. (Whether a store MAY keep such a
-- derived index at all, and whether its staleness is observable, is routed to Lydia as an open
-- ruling; maintaining it transactionally is correct under either answer.)

-- `edge_id` = the relationship resource's own id; NULL for a §80 holder ref-property edge.
-- It is what keys re-derivation and retirement for a relationship, whose adjacency is not keyed by
-- the resource that owns it.
alter table edges add column if not exists edge_id text;

create index if not exists edges_edge_id on edges (scope, edge_id);

-- The two indexes the 0.2.2 profiling found missing. The reverse traversal step filters by `family`
-- (not `fromprop`), so `edges_reverse (scope, fromprop, to_id)` could not be probed per-node and the
-- planner bitmap-scanned the whole family and hash-joined it — 3590 rows x 1199 loops, ~100k heap
-- blocks on the N=1200 dataset. These cover the family-filtered probe in BOTH directions, which is
-- the shape the breadth-first closure issues one of per level.
create index if not exists edges_family_to   on edges (scope, family, to_id);
create index if not exists edges_family_from on edges (scope, family, from_id);
