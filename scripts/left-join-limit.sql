-- Run with psql -X -v ON_ERROR_STOP=1 against a disposable database.
begin;
create temporary table driving (id int primary key, k int);
create temporary table lookup (id int primary key, val int);
insert into driving select i, i % 20 from generate_series(1, 20000) as g(i);
insert into lookup select i, 10 * i from generate_series(1, 16) as g(i);
analyze driving;
analyze lookup;

-- A cheap sort above an expensive grouped subquery can tie the input
-- under fuzzy cost comparison. Planning alone must retain both paths.
select g.k, g.total, l.val from (
    select k, sum(id) as total from driving group by k
) g left join lookup l on l.id = g.k order by g.k limit 0;

-- Point lookups must still return preserved rows with missing references.
select 1 / (count(*) = 1 and min(id) = 17 and count(val) = 0)::int
from (
    select d.id, b.val from driving d
    left join lookup a on a.id = d.k
    left join lookup b on b.id = a.id
    where d.id = 17 limit 50
) as page;

-- Exercise both hits and NULL extensions across a chain of memoized joins.
set local enable_hashjoin = off;
set local enable_mergejoin = off;
with page as (
    select d.id, d.k, coalesce(a.val, 0) + coalesce(b.val, 0) +
        coalesce(c.val, 0) + coalesce(e.val, 0) + coalesce(f.val, 0) +
        coalesce(h.val, 0) + coalesce(j.val, 0) as total
    from driving d
    left join lookup a on a.id = d.k
    left join lookup b on b.id = d.k
    left join lookup c on c.id = d.k
    left join lookup e on e.id = d.k
    left join lookup f on f.id = d.k
    left join lookup h on h.id = d.k
    left join lookup j on j.id = d.k
    order by d.k, d.id desc limit 1010 offset 990
)
select 1 / (count(*) = 1010 and min(id) = 1 and max(id) = 19981
    and bool_and(total = case when k = 0 then 0 else 70 end))::int from page;

-- A filter above the join can discard arbitrarily many ordered rows.
-- A sort cost bound must never become a limit on the input.
select 1 / (min(id) = 17 and count(*) = 3)::int from (
    select d.id from driving d left join lookup l on l.id = d.k
    where l.val is null order by d.id + 0 limit 3
) as page;

select 1 / (count(*) = 10 and count(s.id) = 0)::int
from lookup l left join lateral (
    select d.id from driving d where false and d.k = l.id group by d.id
) s on true where l.id <= 10;
select 1 / (count(*) = 1 and min(n) = 0)::int from (
    select count(*) as n from driving where false group by grouping sets ((k), ())
) as g;
-- An unused many-side is redundant only while grouping hides multiplicity.
select 1 / (count(*) = 16)::int from (
    select l.id from lookup l left join driving d on d.k = l.id group by l.id
) g;
select 1 / (min(n) = 1000 and max(n) = 1000)::int from (
    select l.id, count(*) as n from lookup l left join driving d on d.k = l.id group by l.id
) g;
select 1 / (count(*) = 5)::int from (
    select l.id from lookup l left join driving d on d.k = l.id where d.id <= 5 group by l.id
) g;
select 1 / (count(*) = 16000)::int from (
    select l.id, random() from lookup l left join driving d on d.k = l.id group by l.id, 2
) g;
rollback;
