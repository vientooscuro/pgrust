-- Run as postgres in an isolated copy. Use the unnamed extended protocol
-- for each probe so the permission errors are checked by the portal path.
\set ON_ERROR_STOP on
begin;
set local statement_timeout='5s';
create temporary table page_private(i int);
revoke all on page_private from public;
create function pg_temp.page_visible(int) returns int language sql volatile security definer as 'select $1';
create function pg_temp.page_restricted(int) returns int language sql volatile security definer as 'select $1';
revoke all on function pg_temp.page_restricted(int) from public;
set local role pg_read_all_settings;

select pg_temp.page_visible(1) where false limit $1::bigint
\bind 5
\g

savepoint page_acl;
\set ON_ERROR_STOP off
select i from page_private where false limit $1::bigint
\bind 5
\g
\set rel_state :SQLSTATE
\set ON_ERROR_STOP on
rollback to savepoint page_acl;

\set ON_ERROR_STOP off
select pg_temp.page_restricted(1) where false limit $1::bigint
\bind 5
\g
\set fn_state :SQLSTATE
\set ON_ERROR_STOP on
rollback to savepoint page_acl;
rollback;
select (:'rel_state' = '42501' and :'fn_state' = '42501') as acl_ok \gset
\if :acl_ok
\echo portal relation and target execute permissions passed
\else
\echo unexpected states :rel_state :fn_state
select 1/0;
\endif
