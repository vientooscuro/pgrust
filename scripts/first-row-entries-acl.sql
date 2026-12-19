-- Run as postgres on a disposable local database.
\set ON_ERROR_STOP on
begin;
set local statement_timeout='5s';
create temporary table form_private(i int);
revoke all on form_private from public;
create function pg_temp.form_restricted(int) returns int language sql volatile security definer as 'select $1';
revoke all on function pg_temp.form_restricted(int) from public;
set local role pg_read_all_settings;
savepoint form_acl;
\set ON_ERROR_STOP off
select (select count(*) from form_private), $1::int limit 1
\bind 1
\g
\set rel_state :SQLSTATE
\set ON_ERROR_STOP on
rollback to savepoint form_acl;
\set ON_ERROR_STOP off
select (select pg_temp.form_restricted(1)), $1::int limit 1
\bind 1
\g
\set fn_state :SQLSTATE
\set ON_ERROR_STOP on
rollback to savepoint form_acl;
rollback;
select (:'rel_state'='42501' and :'fn_state'='42501') as acl_ok \gset
\if :acl_ok
\echo subquery relation and function permission checks passed
\else
\echo unexpected states :rel_state :fn_state
select 1/0;
\endif
