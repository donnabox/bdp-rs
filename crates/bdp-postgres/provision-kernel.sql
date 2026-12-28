-- psql only, outside service startup. Dedicated empty database only.
\set ON_ERROR_STOP 1
begin;
\ir new-service.sql
commit;
select epoch from bdp_server_identity;
