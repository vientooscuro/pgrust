-- Disposable, isolated database and superuser. All changes roll back.
-- Setting check_builtin=1 also tests a transactional EXECUTE revocation.
\set ON_ERROR_STOP on
begin;
set local statement_timeout = '8s';
set local enable_nestloop = off;
set local enable_mergejoin = off;
set local enable_indexscan = off;
set local enable_indexonlyscan = off;
set local enable_bitmapscan = off;
set local plan_cache_mode = force_generic_plan;
create schema right_probe_acl;
create table right_probe_acl.d (id int primary key, label text);
create table right_probe_acl.f (id int primary key, fk int);
insert into right_probe_acl.d select i, 'label' from generate_series(1,57) i;
insert into right_probe_acl.f values (1,3), (2,null);
analyze right_probe_acl.f;
analyze right_probe_acl.d;
grant usage on schema right_probe_acl to pg_read_all_settings;
grant select on right_probe_acl.f to pg_read_all_settings;
revoke all on right_probe_acl.d from public;
grant select (id) on right_probe_acl.d to pg_read_all_settings;
savepoint acl_test;
set local role pg_read_all_settings;
\set ON_ERROR_STOP off
select f.id, coalesce(d.label,'missing') from right_probe_acl.d d right join right_probe_acl.f f on d.id=f.fk where f.id=$1::int limit 3
\bind 99
\g
\set colstate :SQLSTATE
\set ON_ERROR_STOP on
rollback to acl_test;
select (:'colstate' = '42501') as col_ok \gset
\if :col_ok
\else
select 1/0;
\endif
grant select (label) on right_probe_acl.d to pg_read_all_settings;
set local role pg_read_all_settings;
select f.id, coalesce(d.label,'missing') as val from right_probe_acl.d d right join right_probe_acl.f f on d.id=f.fk where f.id=$1::int limit 3
\bind 1
\gset
reset role;
select (:'val' = 'label') as visible \gset
\if :visible
\else
select 1/0;
\endif
savepoint check_policy;
alter table right_probe_acl.d enable row level security;
create policy filtered on right_probe_acl.d for select using (id <> 3);
set local role pg_read_all_settings;
select f.id, coalesce(d.label,'missing') as val from right_probe_acl.d d right join right_probe_acl.f f on d.id=f.fk where f.id=$1::int limit 3
\bind 1
\gset
reset role;
select (:'val' = 'missing') as hidden \gset
\if :hidden
\else
select 1/0;
\endif
rollback to check_policy;
\if :{?check_builtin}
\if :check_builtin
savepoint check_exec;
revoke execute on function pg_catalog.textcat(text,text) from public;
set local role pg_read_all_settings;
\set ON_ERROR_STOP off
select f.id, coalesce(d.label || '!', 'missing') from right_probe_acl.d d right join right_probe_acl.f f on d.id=f.fk where f.id=$1::int limit 3
\bind 99
\g
\set fnstate :SQLSTATE
\set ON_ERROR_STOP on
rollback to check_exec;
select (:'fnstate' = '42501') as exec_ok \gset
\if :exec_ok
\else
select 1/0;
\endif
\endif
\endif
rollback;
