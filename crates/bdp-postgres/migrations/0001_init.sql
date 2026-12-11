-- BDP cleanroom — event-sourced postgres store.
--   resources: the append-only revision log. current = latest rev per (scope, id).
--   edges:     the derived projection of every ref-property (traversal + constraint surface),
--              rebuilt from resources in the same transaction as each write.

create table if not exists resources (
    scope        text        not null,
    id           text        not null,
    rev          text        not null,
    ordinal      bigserial,                       -- global append order (the changefeed spine)
    category     text        not null,            -- 'bead' | 'resource'  (open: anticipate non-beads)
    kind         text        not null,
    type_scope   text,                            -- ref<Type>  (bead only)
    type_id      text,
    -- bead payload
    properties   jsonb,
    metadata     jsonb,
    -- generic-resource payload (Representation::Resource)
    content_type text,
    body_text    text,
    body_bin     bytea,
    -- lifecycle / provenance
    op           text        not null,            -- 'create' | 'update' | 'delete' | 'revive'
    provenance   jsonb       not null,
    prev_rev     text,                            -- provenance.previousRevision (before-image)
    transaction  text        not null,
    created_at   timestamptz not null,            -- resource birth, denormalized onto every rev
    committed_at timestamptz not null default now(),
    primary key (scope, id, rev)
);

-- "current" = latest rev per (scope, id), by append order. (A heads table / current flag can be
-- materialized once the write path is wired, if the ordinal scan proves hot.)
create index if not exists resources_head       on resources (scope, id, ordinal desc);
create index if not exists resources_changefeed on resources (scope, ordinal);
create index if not exists resources_kind       on resources (kind text_pattern_ops);  -- isType{exact:false} subtype prefix range scan

create table if not exists edges (
    scope     text    not null,
    fromprop  text    not null,                   -- property path: 'from'/'to' (reified) or 'properties.owner' (owned)
    from_id   text    not null,                   -- holder id
    to_scope  text    not null,
    to_id     text    not null,                   -- target id
    idx       integer,                            -- array position; null otherwise
    family    text    not null,                   -- relationship family (query boundary + constraint scope)
    rev       text    not null,                   -- the holder rev this edge belongs to
    primary key (scope, from_id, fromprop, to_id, rev)
);

-- uniqueness forks by collection type (enforced once the type/constraint layer is wired):
--   set   -> UNIQUE(scope, from_id, fromprop, to_id)
--   array -> UNIQUE(scope, from_id, fromprop, idx)
create index if not exists edges_reverse on edges (scope, fromprop, to_id);   -- reverse traversal
create index if not exists edges_family  on edges (scope, family);            -- family-scoped queries
