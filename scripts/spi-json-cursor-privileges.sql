-- Administrative test on the isolated comparison copy. Only a temporary
-- function's privileges are changed, and only within this transaction.
\set ON_ERROR_STOP on
begin;
set local statement_timeout = '6s';
set local plan_cache_mode = force_generic_plan;
create function pg_temp.card_role_stream(items jsonb) returns refcursor
language plpgsql as $$
declare opened refcursor := 'card_role_probe';
begin
    open opened no scroll for
        select s.k,s.v
        from jsonb_to_recordset(items) as s(k int,v bigint)
        order by s.k, s.v;
    return opened;
end $$;
revoke execute on function pg_temp.card_role_stream(jsonb) from public;
grant execute on function pg_temp.card_role_stream(jsonb) to pg_read_all_settings;
set local role pg_read_all_settings;
select pg_temp.card_role_stream('[{"k":2,"v":22},{"k":1,"v":11}]') as opened \gset
fetch forward 1 from card_role_probe \gset first_
reset role;
revoke execute on function pg_temp.card_role_stream(jsonb) from pg_read_all_settings;
set local role pg_read_all_settings;
fetch forward 4 from card_role_probe \gset second_
close card_role_probe;
savepoint denied;
\set ON_ERROR_STOP off
select pg_temp.card_role_stream('[{"k":3,"v":33}]');
\set denied_state :SQLSTATE
\set ON_ERROR_STOP on
rollback to savepoint denied;
reset role;
grant execute on function pg_temp.card_role_stream(jsonb) to pg_read_all_settings;
set local role pg_read_all_settings;
select pg_temp.card_role_stream('[{"k":4,"v":44}]') as reopened \gset
fetch forward 4 from card_role_probe \gset third_
close card_role_probe;
reset role;
select (:first_k = 1 and :first_v = 11 and :second_k = 2 and :second_v = 22
        and :third_k = 4 and :third_v = 44 and :'denied_state' = '42501') as ok \gset
rollback;
\if :ok
\echo ok open cursor, role change, revoke and regrant
\else
\echo unexpected states :first_k :second_k :third_k :denied_state
select 1/0;
\endif
