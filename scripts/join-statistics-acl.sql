-- Run as postgres on an isolated comparison copy only.
\set ON_ERROR_STOP on
begin;
set local statement_timeout = '15s';
set local enable_seqscan = off;
set local max_parallel_workers_per_gather = 0;
set local plan_cache_mode = force_generic_plan;
create temporary table price_acl_dim(k int primary key,v int);
create temporary table price_acl_fact(id int primary key,a int references price_acl_dim(k),
    b int references price_acl_dim(k),active boolean);
insert into price_acl_dim select i,7*i from generate_series(1,32) g(i);
insert into price_acl_fact select i,1+i%11,nullif(i%13,0),i%7<>0 from generate_series(1,280) g(i);
create index price_acl_bound on price_acl_fact(a,id) where active;
analyze price_acl_dim;
analyze price_acl_fact;
revoke all on price_acl_dim,price_acl_fact from public,pg_read_all_settings;
grant select on price_acl_fact to pg_read_all_settings;
alter table price_acl_fact enable row level security;
create policy show_selected on price_acl_fact for select to pg_read_all_settings using (id%2=0);
-- One integer identifies each expected tuple. Dimension values are in [7,84],
-- so zero uniquely denotes the null-extended side of the second join.
prepare price_acl_lookup(int) as
    select array_agg(1000000*f.id + 1000*x.v + coalesce(y.v,0) order by f.id) as visible_rows
    from price_acl_fact f join price_acl_dim x on f.a=x.k left join price_acl_dim y on f.b=y.k
    where f.active and x.k=$1;
execute price_acl_lookup(3) \gset first_0_
execute price_acl_lookup(8) \gset first_1_
execute price_acl_lookup(3) \gset first_2_
set local role pg_read_all_settings;
savepoint before_grant;
\set ON_ERROR_STOP off
execute price_acl_lookup(3);
\set denied :SQLSTATE
\set ON_ERROR_STOP on
rollback to savepoint before_grant;
release savepoint before_grant;
reset role;
grant select on price_acl_dim to pg_read_all_settings;
set local role pg_read_all_settings;
execute price_acl_lookup(3) \gset even_0_
execute price_acl_lookup(8) \gset even_1_
execute price_acl_lookup(3) \gset even_2_
reset role;
drop index price_acl_bound;
create index price_acl_bound on price_acl_fact(a,b,id) where active;
alter policy show_selected on price_acl_fact using (id%2=1);
set local role pg_read_all_settings;
execute price_acl_lookup(3) \gset odd_0_
execute price_acl_lookup(8) \gset odd_1_
execute price_acl_lookup(3) \gset odd_2_
reset role;
execute price_acl_lookup(3) \gset full_0_
execute price_acl_lookup(8) \gset full_1_
execute price_acl_lookup(3) \gset full_2_
revoke select on price_acl_dim from pg_read_all_settings;
set local role pg_read_all_settings;
savepoint after_revoke;
\set ON_ERROR_STOP off
execute price_acl_lookup(3);
\set revoked :SQLSTATE
\set ON_ERROR_STOP on
rollback to savepoint after_revoke;
release savepoint after_revoke;
reset role;
execute price_acl_lookup(3) \gset last_0_
execute price_acl_lookup(8) \gset last_1_
execute price_acl_lookup(3) \gset last_2_
deallocate price_acl_lookup;
rollback;
select (:'denied'='42501' and :'revoked'='42501'
    and :'first_0_visible_rows'='{2021014,13021000,24021077,46021049,57021035,68021021,79021007,90021084,101021070,123021042,134021028,145021014,156021000,167021077,178021063,200021035,211021021,222021007,233021084,244021070,255021056,277021028}'
    and :'first_1_visible_rows'='{18056035,29056021,40056007,51056084,62056070,73056056,95056028,106056014,117056000,128056077,139056063,150056049,172056021,183056007,194056084,205056070,216056056,227056042,249056014,260056000,271056077}'
    and :'first_2_visible_rows'=:'first_0_visible_rows'
    and :'even_0_visible_rows'='{2021014,24021077,46021049,68021021,90021084,134021028,156021000,178021063,200021035,222021007,244021070}'
    and :'even_1_visible_rows'='{18056035,40056007,62056070,106056014,128056077,150056049,172056021,194056084,216056056,260056000}'
    and :'even_2_visible_rows'=:'even_0_visible_rows'
    and :'odd_0_visible_rows'='{13021000,57021035,79021007,101021070,123021042,145021014,167021077,211021021,233021084,255021056,277021028}'
    and :'odd_1_visible_rows'='{29056021,51056084,73056056,95056028,117056000,139056063,183056007,205056070,227056042,249056014,271056077}'
    and :'odd_2_visible_rows'=:'odd_0_visible_rows'
    and :'full_0_visible_rows'=:'first_0_visible_rows'
    and :'full_1_visible_rows'=:'first_1_visible_rows'
    and :'full_2_visible_rows'=:'first_0_visible_rows'
    and :'last_0_visible_rows'=:'first_0_visible_rows'
    and :'last_1_visible_rows'=:'first_1_visible_rows'
    and :'last_2_visible_rows'=:'first_0_visible_rows'
) as ok \gset
\if :ok
\echo ok prepared joins, row policies, index replacement and permissions
\else
\echo unexpected permission states :denied :revoked
select 1/0;
\endif
