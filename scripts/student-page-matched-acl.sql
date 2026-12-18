-- psql as the superuser. Grant the key alone first, then check RLS.
\set ON_ERROR_STOP on
begin;
create temporary table candidates(k int);
create temporary table pick(k int unique, v text);
insert into candidates values (1),(2),(3);
insert into pick values (1,'ok'),(2,'ok'),(3,'skip');
grant select on candidates to pg_read_all_settings;
grant select(k) on pick to pg_read_all_settings;
set local role pg_read_all_settings;
savepoint denied;
\set ON_ERROR_STOP off
select c.k from candidates c where
    (exists (select 1 from pick p where p.k = c.k)
     and (select p.v from pick p where p.k = c.k) <> 'skip')
    or c.k is null;
\set denial :SQLSTATE
\set ON_ERROR_STOP on
rollback to savepoint denied;
reset role;
grant select on pick to pg_read_all_settings;
alter table pick enable row level security;
create policy even_keys on pick for select using (k%2=0);
set local role pg_read_all_settings;
select c.k from candidates c where
    (exists (select 1 from pick p where p.k = c.k)
     and (select p.v from pick p where p.k = c.k) <> 'skip')
    or c.k is null
\gset allowed_
rollback;
select 'ok' as result where :'denial'='42501' and :'allowed_k'='2'
\gset
\echo :result
