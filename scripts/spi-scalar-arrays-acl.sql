-- Administrative run against the isolated comparison copy, always rolled back.
\set ON_ERROR_STOP on
begin;
set local statement_timeout = '6s';
set local plan_cache_mode = auto;
create temporary table scalar_array_role_row(k integer, v bigint);
grant select on scalar_array_role_row to pg_read_all_settings;
create function pg_temp.scalar_array_role_total(a pg_temp.scalar_array_role_row[], lo integer)
    returns numeric language plpgsql stable as $$
declare r pg_temp.scalar_array_role_row[]; total numeric;
begin
    r := array(select x from unnest(a) x where x.k >= lo order by x.k desc);
    total := coalesce((select sum(x.v) from unnest(r) x), 7);
    return total;
end $$;
grant execute on function pg_temp.scalar_array_role_total(pg_temp.scalar_array_role_row[],integer) to pg_read_all_settings;
set local role pg_read_all_settings;
select pg_temp.scalar_array_role_total(array[]::pg_temp.scalar_array_role_row[],1) as before_grant \gset
reset role;
revoke execute on function pg_catalog.unnest(anyarray) from public;
set local role pg_read_all_settings;
savepoint gate1;
\set ON_ERROR_STOP off
select pg_temp.scalar_array_role_total(array[]::pg_temp.scalar_array_role_row[],1);
\set state1 :SQLSTATE
\set ON_ERROR_STOP on
rollback to savepoint gate1;
reset role;
grant execute on function pg_catalog.unnest(anyarray) to public;
revoke execute on function pg_catalog.int4ge(integer,integer) from public;
set local role pg_read_all_settings;
savepoint gate2;
\set ON_ERROR_STOP off
select pg_temp.scalar_array_role_total(array[]::pg_temp.scalar_array_role_row[],1);
\set state2 :SQLSTATE
\set ON_ERROR_STOP on
rollback to savepoint gate2;
reset role;
grant execute on function pg_catalog.int4ge(integer,integer) to public;
revoke execute on function pg_catalog.sum(bigint) from public;
set local role pg_read_all_settings;
savepoint gate3;
\set ON_ERROR_STOP off
select pg_temp.scalar_array_role_total(array[]::pg_temp.scalar_array_role_row[],1);
\set state3 :SQLSTATE
\set ON_ERROR_STOP on
rollback to savepoint gate3;
reset role;
grant execute on function pg_catalog.sum(bigint) to public;
set local role pg_read_all_settings;
select pg_temp.scalar_array_role_total(array[]::pg_temp.scalar_array_role_row[],1) as after_grant \gset
select pg_temp.scalar_array_role_total(array[row(2,9)::pg_temp.scalar_array_role_row],1) as nonempty \gset
reset role;
select (:before_grant=7 and :after_grant=7 and :nonempty=9 and
    :'state1'='42501' and :'state2'='42501' and :'state3'='42501') as ok \gset
rollback;
\if :ok
\echo ok unnest, comparison and aggregate permissions
\else
\echo unexpected :before_grant :after_grant :nonempty :state1 :state2 :state3
select 1/0;
\endif
