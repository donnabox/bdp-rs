-- Interleave operation boundaries and resource revisions in one ordinal space.
create table if not exists bdp_call_frames (
    ordinal bigint primary key default nextval('resources_ordinal_seq'),
    scope text not null,
    transaction_id text not null,
    committed_at timestamptz not null default now(),
    fields jsonb not null
);
create index if not exists bdp_frames_by_scope on bdp_call_frames (scope, ordinal);
