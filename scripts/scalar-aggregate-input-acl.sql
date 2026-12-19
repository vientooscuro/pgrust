-- Run as postgres on a disposable comparison server.
\set ON_ERROR_STOP on
begin isolation level serializable;
set local statement_timeout = '6s';
set local plan_cache_mode = force_generic_plan;
create temporary table feed_acl_input(id int, v int);
revoke all on pg_temp.feed_acl_input from public;
create function pg_temp.feed_acl_fn(n bigint) returns bigint
    language plpgsql stable as $$ begin return n; end $$;
create function pg_temp.feed_acl_page(g int) returns bigint
    language sql stable as $$
        select pg_temp.feed_acl_fn(coalesce((select sum(v) from pg_temp.feed_acl_input where id=g),0::bigint))
    $$;
grant execute on function pg_temp.feed_acl_page(int) to pg_read_all_settings;
grant execute on function pg_temp.feed_acl_fn(bigint) to public;
grant select (id) on pg_temp.feed_acl_input to pg_read_all_settings;
set local role pg_read_all_settings;
savepoint relation_acl;
\set ON_ERROR_STOP off
select pg_temp.feed_acl_page($1::int)
\bind 0
\g
\set missing_value :SQLSTATE
\set ON_ERROR_STOP on
rollback to savepoint relation_acl;
reset role;
grant select (v) on pg_temp.feed_acl_input to pg_read_all_settings;
set local role pg_read_all_settings;
select pg_temp.feed_acl_page($1::int) as first_allowed
\bind 0
\gset
reset role;
revoke execute on function pg_temp.feed_acl_fn(bigint) from public;
set local role pg_read_all_settings;
savepoint function_acl;
\set ON_ERROR_STOP off
select pg_temp.feed_acl_page($1::int)
\bind 0
\g
\set missing_execute :SQLSTATE
\set ON_ERROR_STOP on
rollback to savepoint function_acl;
reset role;
grant execute on function pg_temp.feed_acl_fn(bigint) to public;
set local role pg_read_all_settings;
select pg_temp.feed_acl_page($1::int) as second_allowed
\bind 0
\gset
reset role;
revoke select (id) on pg_temp.feed_acl_input from pg_read_all_settings;
set local role pg_read_all_settings;
savepoint filter_acl;
\set ON_ERROR_STOP off
select pg_temp.feed_acl_page($1::int)
\bind 0
\g
\set missing_filter :SQLSTATE
\set ON_ERROR_STOP on
rollback to savepoint filter_acl;
rollback;
select (:'missing_value'='42501' and :'first_allowed'='0' and :'missing_execute'='42501'
    and :'second_allowed'='0' and :'missing_filter'='42501') as ok \gset
\if :ok
\echo ok empty aggregate input and nested permissions
\else
\echo unexpected states :missing_value :first_allowed :missing_execute :second_allowed :missing_filter
select 1/0;
\endif
