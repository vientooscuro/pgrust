-- Run in psql as a superuser, using only temporary objects.
\set ON_ERROR_STOP on
begin;
create temporary table entries(
    id int, owner int, x text, a text, b text, c text,
    d text, e text, f text, g text, h text, j text, tag text);
insert into entries(id,owner,tag) values
    (1,1,'ok'),(2,2,'ok'),(3,1,null),(4,1,'no'),(5,2,null);
grant select on entries to pg_read_all_settings;
alter table entries enable row level security;
create policy selected on entries for select using (owner=1);
set local role pg_read_all_settings;
prepare filtered as select count(*) as n,sum(id) as v from entries where tag='ok';
execute filtered
\gset first_
reset role;
alter policy selected on entries using (owner=2);
set local role pg_read_all_settings;
execute filtered
\gset second_
deallocate filtered;
rollback;
select 'ok' as result where :'first_n'='1' and :'first_v'='1'
    and :'second_n'='1' and :'second_v'='2'
\gset
\echo :result
