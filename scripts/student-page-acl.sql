-- Run with psql as a superuser. A pruned join still requires access
-- to every relation, even those in its unplanned lateral subquery.
\set ON_ERROR_STOP on
begin;
create temporary table page_acl_parent(id int);
create temporary table page_acl_link(id int);
create temporary table page_acl_private(id int);
grant select on page_acl_parent, page_acl_link to pg_read_all_settings;
set local role pg_read_all_settings;
-- Verify the role can read the visible inputs.
select p.id from page_acl_parent p join page_acl_link l on l.id=p.id;
savepoint direct;
\set ON_ERROR_STOP off
select p.id
from page_acl_parent p
left join (page_acl_link l join page_acl_private x on l.id=x.id) on l.id=p.id
group by p.id;
\set direct_state :SQLSTATE
\set ON_ERROR_STOP on
rollback to direct;
savepoint nested;
\set ON_ERROR_STOP off
select p.id
from page_acl_parent p
left join (page_acl_link l left join lateral (
    select count(*) n from page_acl_private x where x.id=l.id group by x.id
) n on true) on l.id=p.id and n.n>0
group by p.id;
\set nested_state :SQLSTATE
\set ON_ERROR_STOP on
rollback to nested;
rollback;
-- With ON_ERROR_STOP, \gset must receive exactly one row.
select 'Expected permission errors for both pruned inputs.' as result
where :'direct_state' = '42501' and :'nested_state' = '42501' \gset
\echo :result
