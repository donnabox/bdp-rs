-- psql only, outside service startup. Dedicated empty database only.
\set ON_ERROR_STOP 1
begin;
set local search_path = public, pg_catalog;
do $$ begin perform pg_advisory_xact_lock(623, 1); end $$;
do $$ begin
 if exists (select 1 from pg_class where relnamespace='public'::regnamespace) then
   raise exception 'expected an empty service database';
 end if;
end $$;
\ir migrations/0001_init.sql
\ir migrations/0002_rel_as_resource.sql
\ir migrations/0003_call_frames.sql
\ir migrations/0004_call_replay.sql
create table bdp_server_identity(scope text primary key check(scope='bdp'), epoch text not null);
insert into bdp_server_identity values ('bdp',gen_random_uuid()::text);
create table bdp_change_epochs(scope text primary key, epoch text not null);
insert into bdp_change_epochs select * from bdp_server_identity;
create table bdp_installations(scope text primary key, epoch text not null,digest text not null);
create table bdp_page_domains(scope text not null, epoch text not null, secret bytea not null
 check (octet_length(secret)=32), primary key(scope,epoch));
insert into bdp_page_domains select scope,epoch,uuid_send(gen_random_uuid()) || uuid_send(gen_random_uuid()) from bdp_server_identity;
create table bdp_page_cuts(cut text primary key, scope text not null, items text[] not null);
create table bdp_page_windows(token text primary key, cut text not null references bdp_page_cuts on delete cascade,
 parent text, first_row integer not null check(first_row>0), page_size integer not null check(page_size>0),
 markdown boolean not null, expires timestamptz not null, unique(parent,markdown));
create index bdp_page_expiry on bdp_page_windows(cut,expires);
commit;
select epoch from bdp_server_identity;
