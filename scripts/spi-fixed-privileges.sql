-- Only on a disposable isolated copy as a superuser. All changes roll back.
\set ON_ERROR_STOP on
begin;
set local statement_timeout = '8s';
set local plan_cache_mode = auto;
create schema spi_fixed_checks;
create table spi_fixed_checks.rec(k int, v int);
create function spi_fixed_checks.sorted(a spi_fixed_checks.rec[], wanted int)
returns int language plpgsql as $$
declare items spi_fixed_checks.rec[];
begin
    items := array(select x from unnest(a) x where x.k >= wanted order by x.k desc);
    return cardinality(items);
end $$;
create function spi_fixed_checks.total(a spi_fixed_checks.rec[])
returns bigint language plpgsql as $$
begin
    return coalesce((select sum(x.v) from unnest(a) x), 0::bigint);
end $$;
create function spi_fixed_checks.keys(j jsonb)
returns int language plpgsql as $$
declare r record; n int := 0;
begin
    for r in select x.k from jsonb_to_recordset(j) x(k int) order by x.k
    loop n := n*10 + r.k; end loop;
    return n;
end $$;
grant usage on schema spi_fixed_checks to pg_read_all_settings;
grant execute on all functions in schema spi_fixed_checks to pg_read_all_settings;
set local role pg_read_all_settings;
select spi_fixed_checks.sorted(null,1), spi_fixed_checks.total(null), spi_fixed_checks.keys('[]');
select spi_fixed_checks.sorted(array[row(9,1)::spi_fixed_checks.rec],1),
       spi_fixed_checks.total(array[row(9,1)::spi_fixed_checks.rec]),
       spi_fixed_checks.keys('[{"k":2},{"k":1}]');
reset role;
savepoint before_deny;
revoke execute on function pg_catalog.unnest(anyarray) from public;
set local role pg_read_all_settings;
\set ON_ERROR_STOP off
select spi_fixed_checks.sorted(null,1);
\set unnest_code :SQLSTATE
\set ON_ERROR_STOP on
rollback to savepoint before_deny;
revoke execute on function pg_catalog.int4ge(int,int) from public;
set local role pg_read_all_settings;
\set ON_ERROR_STOP off
select spi_fixed_checks.sorted('{}'::spi_fixed_checks.rec[],1);
\set comparison_code :SQLSTATE
\set ON_ERROR_STOP on
rollback to savepoint before_deny;
revoke execute on function pg_catalog.sum(int) from public;
set local role pg_read_all_settings;
\set ON_ERROR_STOP off
select spi_fixed_checks.total(null);
\set aggregate_code :SQLSTATE
\set ON_ERROR_STOP on
rollback to savepoint before_deny;
revoke execute on function pg_catalog.jsonb_to_recordset(jsonb) from public;
set local role pg_read_all_settings;
\set ON_ERROR_STOP off
select spi_fixed_checks.keys('[]');
\set cursor_code :SQLSTATE
\set ON_ERROR_STOP on
rollback to savepoint before_deny;
set local role pg_read_all_settings;
select spi_fixed_checks.sorted(null,1), spi_fixed_checks.total(null), spi_fixed_checks.keys('[]');
rollback;
select (:'unnest_code' = '42501' and :'comparison_code' = '42501'
    and :'aggregate_code' = '42501' and :'cursor_code' = '42501') as acl_ok \gset
\if :acl_ok
\echo SPI function, operator, aggregate and cursor grants passed
\else
\echo unexpected states :unnest_code :comparison_code :aggregate_code :cursor_code
select 1/0;
\endif
