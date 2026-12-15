-- An unsettled reservation must survive a crash. Never redispatch it on timeout.
create table if not exists bdp_call_replay (
    scope text not null,
    invocation bytea not null,
    result bytea,
    primary key (scope, invocation)
);
