-- Run as postgres on an isolated copy. Exercise Bind even on an empty range.
\set ON_ERROR_STOP on
begin;
set local statement_timeout = '6s';
set local enable_hashjoin = off;
set local enable_mergejoin = off;
set local enable_bitmapscan = off;
set local enable_seqscan = off;
set local enable_indexonlyscan = off;
create schema outer_probe_access;
grant usage on schema outer_probe_access to pg_read_all_settings;
set local search_path = outer_probe_access, pg_catalog;
create table events(ts timestamptz, tag int, ref int, live boolean);
create index on events (ts) where live;
create table labels(id int primary key, label text);
insert into labels values (1, 'alpha');
insert into events values ('2024-01-01 00:01+00', 1, 1, true);
create function restricted(int) returns int language sql volatile security definer as 'select $1';
revoke all on function restricted(int) from public;
revoke all on labels from public;
grant select on events to pg_read_all_settings;
set local role pg_read_all_settings;
savepoint check_inner;
\set ON_ERROR_STOP off
select s.tag, l.label from events s left join labels l on l.id=s.ref
where s.live and s.ts >= $1::timestamptz and s.tag=$2::int order by s.ts,l.label limit 20
\bind '2024-01-01 00:00+00' 7
\g
\set inner_state :SQLSTATE
\set ON_ERROR_STOP on
rollback to savepoint check_inner;
reset role;
grant select on labels to pg_read_all_settings;
set local role pg_read_all_settings;
savepoint check_target;
\set ON_ERROR_STOP off
select restricted(s.tag), l.label from events s left join labels l on l.id=s.ref
where s.live and s.ts >= $1::timestamptz and s.tag=$2::int order by s.ts,l.label limit 20
\bind '2024-01-01 00:00+00' 7
\g
\set target_state :SQLSTATE
\set ON_ERROR_STOP on
rollback to savepoint check_target;
reset role;
grant execute on function restricted(int) to pg_read_all_settings;
set local role pg_read_all_settings;
select restricted(s.tag), l.label from events s left join labels l on l.id=s.ref
where s.live and s.ts >= $1::timestamptz and s.tag=$2::int order by s.ts,l.label limit 20
\bind '2024-01-01 00:00+00' 7
\g
\set n :ROW_COUNT
rollback;
select (:'inner_state'='42501' and :'target_state'='42501' and :n=0) as ok \gset
\if :ok
\echo ok range inner and target permissions
\else
\echo unexpected states :inner_state :target_state :n
select 1/0;
\endif
