-- On a disposable comparison database as postgres. All DDL rolls back.
-- No privileges on system objects are changed.
\set ON_ERROR_STOP on
begin isolation level serializable read write;
set local statement_timeout='6s';
set local enable_seqscan=off;
set local enable_indexonlyscan=off;
set local enable_bitmapscan=off;
set local enable_hashjoin=off;
set local enable_mergejoin=off;
set local enable_memoize=off;
create schema page_ssi_acl;
create table page_ssi_acl.src(id int primary key, fk int, hidden int);
create table page_ssi_acl.dim(id int primary key, val int, hidden int);
insert into page_ssi_acl.src values (1,1,20),(2,2,30);
insert into page_ssi_acl.dim select i,i*10,-1 from generate_series(1,200) t(i);
grant usage on schema page_ssi_acl to pg_read_all_settings;
revoke all on page_ssi_acl.src,page_ssi_acl.dim from public;
grant select(id,fk) on page_ssi_acl.src to pg_read_all_settings;
grant select(id,val) on page_ssi_acl.dim to pg_read_all_settings;
set local role pg_read_all_settings;

select id,fk from page_ssi_acl.src order by id limit $1::bigint
\bind 1
\gset page_
select s.id,case when d.id is null then -1 else d.val end as value
from page_ssi_acl.src s left join page_ssi_acl.dim d on d.id=s.fk order by s.id limit $1::bigint
\bind 1
\gset join_

savepoint denied;
\set ON_ERROR_STOP off
select id,hidden from page_ssi_acl.src order by id limit $1::bigint
\bind 1
\g
\set walk_state :SQLSTATE
rollback to savepoint denied;
select id,hidden from page_ssi_acl.src where id=$1::int limit $2::bigint
\bind 99 1
\g
\set key_state :SQLSTATE
rollback to savepoint denied;
select s.id,d.hidden from page_ssi_acl.src s left join page_ssi_acl.dim d on d.id=s.fk where s.id=$1::int limit $2::bigint
\bind 99 1
\g
\set inner_state :SQLSTATE
\set ON_ERROR_STOP on
rollback to savepoint denied;
reset role;

alter table page_ssi_acl.dim enable row level security;
create policy visible on page_ssi_acl.dim for select using (id>1);
set local role pg_read_all_settings;
select s.id,case when d.id is null then -1 else d.val end as value
from page_ssi_acl.src s left join page_ssi_acl.dim d on d.id=s.fk order by s.id limit $1::bigint
\bind 1
\gset hidden_
reset role;
alter table page_ssi_acl.src enable row level security;
create policy visible on page_ssi_acl.src for select using (id>1);
set local role pg_read_all_settings;
select id,fk from page_ssi_acl.src order by id limit $1::bigint
\bind 1
\gset filtered_
reset role;
select id,fk from page_ssi_acl.src order by id limit $1::bigint
\bind 1
\gset owner_
rollback;

select (:'page_id'='1' and :'join_value'='10' and :'walk_state'='42501'
        and :'key_state'='42501' and :'inner_state'='42501' and :'hidden_value'='-1'
        and :'filtered_id'='2' and :'owner_id'='1') as matched
\gset
\if :matched
\echo SSI portal column permissions and row policies passed
\else
\echo unexpected states :walk_state :key_state :inner_state
select 1/0;
\endif
