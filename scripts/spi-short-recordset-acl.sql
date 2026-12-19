-- Run as postgres on an isolated comparison copy only.
\set ON_ERROR_STOP on
begin;
set local statement_timeout = '6s';
set local plan_cache_mode = force_generic_plan;
create function pg_temp.recordset_acl(j jsonb) returns int language plpgsql stable as $$
declare r record;
begin
    for r in select x.k from jsonb_to_recordset(j) as x(k bigint)
        order by case when x.k > 0 then 0 else 1 end
    loop
        return r.k;
    end loop;
    return null;
end $$;
grant execute on function pg_temp.recordset_acl(jsonb) to pg_read_all_settings;
set local role pg_read_all_settings;
select pg_temp.recordset_acl('[{"k":-4},{"k":2}]') as first_allowed \gset
reset role;
revoke execute on function pg_catalog.int84gt(bigint, integer) from public;
set local role pg_read_all_settings;
savepoint predicate;
\set ON_ERROR_STOP off
select pg_temp.recordset_acl('[{"k":null}]');
\set op_state :SQLSTATE
\set ON_ERROR_STOP on
rollback to savepoint predicate;
reset role;
grant execute on function pg_catalog.int84gt(bigint, integer) to public;
revoke execute on function pg_catalog.jsonb_to_recordset(jsonb) from public;
set local role pg_read_all_settings;
savepoint reader;
\set ON_ERROR_STOP off
select pg_temp.recordset_acl('[{"k":2}]');
\set reader_state :SQLSTATE
\set ON_ERROR_STOP on
rollback to savepoint reader;
reset role;
grant execute on function pg_catalog.jsonb_to_recordset(jsonb) to public;
set local role pg_read_all_settings;
select pg_temp.recordset_acl('[{"k":-3},{"k":1}]') as second_allowed \gset
rollback;
select (:'first_allowed'='2' and :'second_allowed'='1' and
        :'op_state'='42501' and :'reader_state'='42501') as ok \gset
\if :ok
\echo ok recordset and comparison permissions
\else
\echo unexpected states :first_allowed :op_state :reader_state :second_allowed
select 1/0;
\endif
