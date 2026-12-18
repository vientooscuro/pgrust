-- Disposable database, superuser. Both failures must be raised at Bind,
-- even when the driving unique probe returns no rows.
\set ON_ERROR_STOP on
begin;
set local statement_timeout = '8s';
set local enable_seqscan = off;
set local enable_indexonlyscan = off;
set local enable_mergejoin = off;
set local enable_hashjoin = off;
set local enable_bitmapscan = off;
create schema lookup_permissions;
create table lookup_permissions.a (id int primary key, k int);
create table lookup_permissions.b (id int primary key, s text);
insert into lookup_permissions.a values (1, 2), (2, null);
insert into lookup_permissions.b select i, 'ok' from generate_series(1,2000) t(i);
analyze lookup_permissions.a;
analyze lookup_permissions.b;
grant usage on schema lookup_permissions to pg_read_all_settings;
grant select on lookup_permissions.a to pg_read_all_settings;
revoke all on lookup_permissions.b from public;
savepoint table_permission;
set local role pg_read_all_settings;
\set ON_ERROR_STOP off
select a.id, b.s || '!' from lookup_permissions.a a left join lookup_permissions.b b on a.k = b.id where a.id = $1::int limit 3
\bind 99
\g
\set rel :SQLSTATE
\set ON_ERROR_STOP on
rollback to savepoint table_permission;
grant select on lookup_permissions.b to pg_read_all_settings;
set local role pg_read_all_settings;
select a.id, b.s || '!' from lookup_permissions.a a left join lookup_permissions.b b on a.k = b.id where a.id = $1::int limit 3
\bind 1
\g
reset role;
revoke execute on function pg_catalog.textcat(text,text) from public;
set local role pg_read_all_settings;
\set ON_ERROR_STOP off
select a.id, b.s || '!' from lookup_permissions.a a left join lookup_permissions.b b on a.k = b.id where a.id = $1::int limit 3
\bind 99
\g
\set fn :SQLSTATE
\set ON_ERROR_STOP on
rollback;
select (:'rel' = '42501' and :'fn' = '42501') as acl_ok \gset
\if :acl_ok
\echo lookup relation and projection permissions passed
\else
\echo unexpected permission states :rel :fn
select 1/0;
\endif
