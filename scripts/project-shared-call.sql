-- Run with psql and permission to enable function statistics.
\set ON_ERROR_STOP on
begin;
set local track_functions = 'all';
create temporary table charges(id int, day date, other_day date, kind text default 'active');
insert into charges(id,day,other_day) values (1,date '2026-01-01',date '2026-01-05'), (2,date '2026-01-02',null), (3,null,date '2026-01-04');
create function pg_temp.rate_json(i int) returns jsonb language sql stable as
    'select jsonb_build_object(''v'',i) from charges where id=i';
create function pg_temp.rate_num(i int, d date) returns int language sql stable as
    'select case when d is null then null else i+extract(day from d)::int end from charges where id=i';
-- A non-selected case arm must never run, even when it occurs more than once.
create function pg_temp.fail_call(i int) returns int language sql stable as
    'select 1/(i-i) from charges where id=i';
create temporary table observed as
select id, case when pg_temp.rate_json(id) is not null then (pg_temp.rate_json(id)->>'v')::int end as r,
    coalesce(pg_temp.rate_num(id,day),0) + coalesce(pg_temp.rate_num(id,day),0) as due,
    case when id<0 then pg_temp.fail_call(id) + pg_temp.fail_call(id) else id end as guarded
from charges order by id;
select 'checked projected values' as values_ok where
    (select count(*) from observed)=3 and
    not exists (select * from observed except values (1,1,4,1), (2,2,8,2), (3,3,0,3)) \gset
select funcname,calls from pg_stat_xact_user_functions where funcname in ('rate_json','rate_num','fail_call') order by funcname;
select 'stable calls evaluated once per row' as result
where (select calls from pg_stat_xact_user_functions where funcname='rate_json')=3
    and (select calls from pg_stat_xact_user_functions where funcname='rate_num')=3
    and not exists (select 1 from pg_stat_xact_user_functions where funcname='fail_call' and calls>0) \gset
\echo :result
-- A different second argument must get a separate value, including nulls.
select 'checked distinct arguments' as args_ok where not exists (
    select id,pg_temp.rate_num(id,day),pg_temp.rate_num(id,other_day) from charges
    except values (1,2,6), (2,4,null), (3,null,7)
) \gset
-- A lazy scalar subplan in another CASE arm does not change the argument.
create temporary table guarded as
    select c.id, case
        when c.kind in ('cancelled','refunded','void') then (select d.id from charges d where d.id=c.id)
        when pg_temp.rate_json(c.id) is not null then (pg_temp.rate_json(c.id)->>'v')::int
    end as actual from charges c;
select funcname,calls from pg_stat_xact_user_functions where funcname='rate_json';
select 'checked nested expressions' as nested_ok where
    (select calls from pg_stat_xact_user_functions where funcname='rate_json')=6
    and not exists (select 1 from guarded where actual is distinct from id) \gset
-- Do not reuse results across an expression with a volatile input.
create temporary sequence picks;
create temporary table isolated as
select id, case when kind in ('other','ignored','void') then 0
    when pg_temp.rate_json(id) is not null and nextval('picks') > 0 then (pg_temp.rate_json(id)->>'v')::int
    end as actual
from charges;
select 'checked volatile barrier' as barrier_ok where
    (select calls from pg_stat_xact_user_functions where funcname='rate_json')=12
    and (select last_value from picks)=3
    and not exists (select 1 from isolated where actual is distinct from id) \gset
rollback;
