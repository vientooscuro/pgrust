-- Run under psql as a superuser. Only the second owner has more
-- than five matches visible to the restricted role.
\set ON_ERROR_STOP on
begin;
create temp table owner_row(id int primary key);
create temp table fact_row(id int, owner_id int, kind int);
create index on fact_row(owner_id);
create temp table kind_row(id int primary key, deleted bool);
insert into owner_row values (1), (2), (3);
insert into kind_row select i, false from generate_series(1,10) g(i);
insert into fact_row select i, 1, i from generate_series(1,10) g(i);
insert into fact_row select i, 2, 2 from generate_series(1,6) g(i);
insert into fact_row select i, i+100, 1 from generate_series(1,500) g(i);
analyze fact_row;
grant select on owner_row, fact_row to pg_read_all_settings;
set local role pg_read_all_settings;
savepoint denied;
\set ON_ERROR_STOP off
select o.id from owner_row o where (select count(f.id) from fact_row f left join kind_row d on f.kind=d.id
where f.owner_id=o.id and not d.deleted)>5 limit 5;
\set denial :SQLSTATE
\set ON_ERROR_STOP on
rollback to savepoint denied;
reset role;
grant select on kind_row to pg_read_all_settings;
alter table kind_row enable row level security;
create policy evens on kind_row for select using (id%2=0);
set local role pg_read_all_settings;
select o.id from owner_row o where (select count(f.id) from fact_row f left join kind_row d on f.kind=d.id
where f.owner_id=o.id and not d.deleted)>5 limit 5
\gset allowed_
rollback;
select 'ok' as result where :'denial'='42501' and :'allowed_id'='2'
\gset
\echo :result
