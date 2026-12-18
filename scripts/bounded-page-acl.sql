\set ON_ERROR_STOP on
begin;
set local statement_timeout = '8s';
create schema bounded_page_acl;
create table bounded_page_acl.d(k int primary key, a text, b text);
insert into bounded_page_acl.d select i, 'v', 'n' from generate_series(1,80) t(i);
analyze bounded_page_acl.d;
grant usage on schema bounded_page_acl to pg_read_all_settings;
grant select(k,a) on bounded_page_acl.d to pg_read_all_settings;
prepare ordered_page(bigint) as select k,a from bounded_page_acl.d order by k limit $1;
prepare filtered_page(int,bigint) as select k,a from bounded_page_acl.d where k=$1 limit $2;
execute ordered_page(1);
set local role pg_read_all_settings;
execute filtered_page(1,1);
savepoint denied;
\set ON_ERROR_STOP off
select k,b from bounded_page_acl.d order by k limit $1
\bind 5
\g
\set col :SQLSTATE
rollback to denied;
select k,b from bounded_page_acl.d where k=$1::int limit $2
\bind 999 2
\g
\set empty :SQLSTATE
\set ON_ERROR_STOP on
rollback to denied;
reset role;
alter table bounded_page_acl.d enable row level security;
create policy filter_visible on bounded_page_acl.d for select using(k>7);
set local role pg_read_all_settings;
execute ordered_page(1) \gset row_
execute filtered_page(7,2);
\set filtered :ROW_COUNT
reset role;
execute ordered_page(1) \gset owner_
rollback;
select (:'col'='42501' and :'empty'='42501' and :'row_k'='8' and :'owner_k'='1' and :'filtered'='0') as checked \gset
\if :checked
\echo page roles and row policies passed
\else
\echo unexpected states :col :empty :row_k :owner_k :filtered
select 1/0;
\endif
