-- BDP cleanroom — durable run-bead journal (Lumen formula run persistence; Shelly, 2026-11-15).
--   runs: execution state for DURABLE formula runs — run-id, the declaration's storage class, the
--         resumable step cursor + checkpoint, and the settled Reply. The run-bead's representation,
--         its lifecycle revisions and its `events` channel live in `resources` (the run-bead IS a
--         bead); this table carries only what the revision log can't: the resume point.
--   Durability = being in a run. An `ephemerable` declaration never lands a row (never-touch-disk):
--         the durable run-bead is the persistence unit; ephemeral runs are live-only, lost on crash.
--   Storage class comes from the formula DECLARATION, never a per-call parameter.

create table if not exists runs (
    scope         text        not null,
    run_id        text        not null,
    declaration   text        not null,           -- ref<formula declaration> the run instantiates
    storage_class text        not null,           -- 'durable' | 'ephemerable'  (from the DECLARATION)
    status        text        not null,           -- 'pending' | 'running' | 'settled' | 'failed'
    step_cursor   bigint      not null default 0, -- resume point: the last completed effect boundary
    checkpoint    jsonb,                           -- opaque continuation payload at step_cursor
    reply         jsonb,                           -- settled Result<T,E> as the §5 non-kind DU
                                                   -- {"Ok":<T>} / {"Err":<E>}; null until terminal
    compensator   jsonb,                           -- RESERVED SEAM — F15 compensation (Appendix A).
                                                   -- Not written, not read. Leave empty until F15 lands.
    created_at    timestamptz not null default now(),
    updated_at    timestamptz not null default now(),
    primary key (scope, run_id)
);

-- restart/resume scans only in-flight durable runs.
create index if not exists runs_resumable on runs (scope) where status = 'running';
