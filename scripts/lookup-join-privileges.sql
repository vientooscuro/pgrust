-- Ordinary relations in a transaction on the disposable comparison server.
-- The driver and both inner relations are first exercised without RLS.
\set ON_ERROR_STOP on
begin;
set local statement_timeout='8s';
set local plan_cache_mode=force_generic_plan;
set local join_collapse_limit=1;
set local random_page_cost=1;
create schema lookup_guard_case;
set local search_path=lookup_guard_case,pg_catalog;
create table fact(k int primary key,grp int,fk int);
create index on fact(grp,k);
create table dim(label text,k int primary key,category text collate "C");
create table tiny(label text,k int primary key,link int);
insert into fact select i,i%40,case when i<=3 then i*10 else 20 end from generate_series(1,81) as g(i);
insert into dim select 'v'||i,i,case when i=30 then 'OK' else 'ok' end from generate_series(1,2500) as g(i);
insert into tiny values ('t1',1,2),('t2',2,1),('t3',3,null);
analyze fact;
analyze dim;
analyze tiny;
revoke all on fact,dim,tiny from public,pg_read_all_settings;
grant usage on schema lookup_guard_case to pg_read_all_settings;
grant select(k,grp,fk) on fact to pg_read_all_settings;
grant select(k,label) on dim to pg_read_all_settings;
grant select on tiny to pg_read_all_settings;
set local enable_seqscan=off;
set local enable_bitmapscan=off;
set local enable_indexonlyscan=off;
set local enable_hashjoin=off;
set local enable_mergejoin=off;
set local enable_memoize=off;
select x.k as id,coalesce(y.label,'absent') as label
  from fact x left join dim y on y.k=x.fk and y.category='ok'
  where x.k=$1 limit $2 \parse guarded_text
\bind_named guarded_text 1 1 \gset first_
\bind_named guarded_text 3 1 \gset filtered_
set local role pg_read_all_settings;
savepoint denied;
\set ON_ERROR_STOP off
\bind_named guarded_text -1 1 \g
\set denied :SQLSTATE
\set ON_ERROR_STOP on
rollback to savepoint denied;
release savepoint denied;
reset role;
grant select(category) on dim to pg_read_all_settings;
set local role pg_read_all_settings;
\bind_named guarded_text 2 1 \gset allowed_
\bind_named guarded_text 3 1 \gset repeated_

select x.k as id,coalesce(y.label,'absent') as label
  from fact x left join dim y on y.k=x.fk
  where x.grp=$1 order by x.k limit $2 \parse guarded_walk
\bind_named guarded_walk 1 1 \gset walked_
reset role;
revoke select(k) on dim from pg_read_all_settings;
set local role pg_read_all_settings;
savepoint revoked;
\set ON_ERROR_STOP off
\bind_named guarded_walk 1 1 \g
\set revoked :SQLSTATE
\set ON_ERROR_STOP on
rollback to savepoint revoked;
release savepoint revoked;
reset role;
grant select(k) on dim to pg_read_all_settings;

set local enable_indexscan=off;
set local enable_seqscan=on;
set local role pg_read_all_settings;
select x.k as id,coalesce(y.label,'absent') as label
  from fact x left join tiny y on y.k=x.k where x.k=$1 limit $2 \parse guarded_constant
\bind_named guarded_constant 2 1 \gset visible_key_
\bind_named guarded_constant 7 1 \gset missing_key_
set local enable_nestloop=off;
set local enable_hashjoin=on;
select x.k as id,coalesce(y.label,'absent') as a,coalesce(z.label,'absent') as b
  from fact x left join tiny y on y.k=x.k left join tiny z on z.k=y.link
  order by x.k limit $1 \parse guarded_hash
\bind_named guarded_hash 1 \gset positive_hash_
reset role;

alter table tiny enable row level security;
create policy tiny_policy on tiny for select to pg_read_all_settings using (k=1);
set local role pg_read_all_settings;
\bind_named guarded_hash 1 \gset one_hash_
\bind_named guarded_constant 2 1 \gset hidden_key_
reset role;
alter policy tiny_policy on tiny using (k=2);
set local role pg_read_all_settings;
\bind_named guarded_hash 1 \gset two_hash_
\bind_named guarded_constant 2 1 \gset exposed_key_
reset role;

set local enable_nestloop=on;
set local enable_hashjoin=off;
set local enable_indexscan=on;
set local enable_seqscan=off;
alter table dim enable row level security;
create policy dim_policy on dim for select to pg_read_all_settings using (k=10);
alter table fact enable row level security;
create policy fact_policy on fact for select to pg_read_all_settings using (k>1);
set local role pg_read_all_settings;
\bind_named guarded_walk 1 1 \gset narrowed_
\bind_named guarded_text 2 1 \gset restricted_
reset role;
alter policy dim_policy on dim using (k=20);
set local role pg_read_all_settings;
\bind_named guarded_text 2 1 \gset changed_
reset role;
rollback;
select (:'denied'='42501' and :'revoked'='42501'
    and :'first_label'='v10' and :'filtered_label'='absent'
    and :'allowed_label'='v20' and :'repeated_label'='absent'
    and :'walked_id'='1' and :'walked_label'='v10'
    and :'visible_key_label'='t2' and :'missing_key_label'='absent'
    and :'positive_hash_id'='1' and :'positive_hash_a'='t1' and :'positive_hash_b'='t2'
    and :'one_hash_a'='t1' and :'one_hash_b'='absent' and :'hidden_key_label'='absent'
    and :'two_hash_a'='absent' and :'two_hash_b'='absent' and :'exposed_key_label'='t2'
    and :'narrowed_id'='41' and :'narrowed_label'='absent'
    and :'restricted_label'='absent' and :'changed_label'='v20') as passed \gset
\if :passed
\echo ok residual filter, prefix, fixed and hash keys with changed role and policy
\else
select 1/0;
\endif
