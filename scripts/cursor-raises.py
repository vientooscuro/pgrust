"""A cursor's FETCH 3 over statements that raise at a row past the third: what PostgreSQL returns must not be an error here
that PostgreSQL's reader would meet later or never. Run against each server and compare: cursor-raises.py "<conninfo>".
A 0A000 is a refusal, printed as such; `differs.py`-style reading is a plain diff of the two outputs."""
import itertools
import sys

import psycopg

pq = psycopg.pq
SETUP = """drop schema if exists cur_raises cascade; create schema cur_raises; set search_path = cur_raises;
create table a(k int primary key, v int, w text); insert into a select g, g % 7, 'a' || g from generate_series(1, 3000) g;
create table b(k int primary key, v int, w text); insert into b select g, g % 5, 'b' || g from generate_series(1, 3000) g;
create table c(k int, v int); insert into c select g % 50, g from generate_series(1, 400) g; create index on c(k);
create table p(k int, v int) partition by range (k); create table p1 partition of p for values from (0) to (1000);
create table p2 partition of p for values from (1000) to (4000); insert into p select g, g % 3 from generate_series(1, 3000) g; create index on p(k);
vacuum analyze a; vacuum analyze b; vacuum analyze c; vacuum analyze p"""
# {r}: the raising test, at k = 1501 of the relation it reads; {n}: the same rows without it
BAD = {"filter": "{x}.k / ({x}.k - 1501) > -9000", "none": "{x}.k > 0"}
SHAPES = {
    "merge of arms": "select k from (select a.k from a where {a} union all select b.k from b where {b}) x order by k",
    "merge of joins": "select k from (select a.k from a join b on b.k = a.k where {a} union all select b.k from b join a on a.k = b.k where {b}) x order by k",
    "merge of partitions": "select p.k from p where {p} order by p.k",
    "partitions joined": "select p.k, a.v from p join a on a.k = p.k where {p} order by p.k",
    "append": "select a.k from a where {a} union all select b.k from b where {b}",
    "hash join, outer": "select a.k, c.v from a join c on c.k = a.v where {a}",
    "hash join, outer sorted below": "select x.k, c.v from (select a.k, a.v from a where {a} order by a.k offset 0) x join c on c.k = x.v",
    "hash join, outer grouped": "select x.k, b.w from (select a.k, count(*) n from a where {a} group by a.k) x join b on b.k = x.k",
    "hash join, inner": "select b.k, a.w from b join a on a.k = b.k and {a}",
    "left join": "select a.k, c.v from a left join c on c.k = a.k where {a}",
    "right join": "select c.v, a.k from c right join a on c.k = a.k where {a}",
    "full join": "select a.k, c.v from (select * from a where {a}) a full join c on c.k = a.k",
    "drained tail": "select a.k / (a.k - 1501), c.v from c right join a on c.k = a.k",
    "full tail": "select a.k / (a.k - 1501), c.v from c full join a on c.k = a.k",
    "anti": "select a.k from a where not exists (select 1 from c where c.k = a.k) and {a}",
    "semi": "select a.k from a where exists (select 1 from b where b.k = a.k) and {a}",
    "semi, inner": "select b.k from b where exists (select 1 from a where a.k = b.k and {a})",
    "cte twice": "with x as materialized (select a.k from a where {a}) select k from x union all select k + 5 from x",
    "cte joined": "with x as materialized (select a.k, a.v from a where {a}) select x.k, y.v from x join x y on y.k = x.k",
    "recursion": "with recursive r(k) as (select 1 union all select r.k + 1 from r join a on a.k = r.k where {a} and r.k < 2000) select k from r",
    "recursion through a cte": "with recursive r(k) as (select 1 union all select r.k + 1 from r join a on a.k = r.k where {a} and r.k < 2000), x as materialized (select k from r) select x.k from x union all select k from r",
    "recursion through a sorted cte": "with recursive r(k) as (select 1 union all select r.k + 1 from r join a on a.k = r.k where {a} and r.k < 2000), x as materialized (select k from r order by k) select k from x limit 1900",
    "union": "select a.k from a where {a} union select b.k from b where {b}",
    "union, sorted": "select a.k from a where {a} union select b.k from b where {b} order by 1",
    "intersect": "select a.k from a where {a} intersect all select b.k from b",
    "except": "select a.k from a where {a} except select c.k from c",
    "window": "select a.k, row_number() over (order by a.k) from a where {a}",
    "window, partitioned": "select a.k, count(*) over (partition by a.k) from a where {a}",
    "group, sorted": "select a.k, count(*) from a where {a} group by a.k order by a.k",
    "distinct on": "select distinct on (a.k) a.k, a.v from a where {a} order by a.k",
    "scalar subquery": "select b.k, (select a.v from a where a.k = b.k and {a}) from b",
    "nest": "select a.k, x.v from a, lateral (select c.v from c where c.k = a.v limit 2) x where {a}",
    "outer is an append": "select x.k, c.v from (select a.k, a.v from a where {a} union all select b.k, b.v from b where {b}) x join c on c.k = x.v",
    "outer is an append, left": "select x.k, c.v from (select a.k, a.v from a where {a} union all select b.k, b.v from b where {b}) x left join c on c.k = x.v",
    "outer is a join": "select a.k, c.v from a join b on b.k = a.k join c on c.k = b.v where {a}",
    "outer is a sorted group": "select x.k, c.v from (select a.k, max(a.v) v from a where {a} group by a.k order by a.k) x join c on c.k = x.v",
    "outer is a window": "select x.k, c.v from (select a.k, a.v, row_number() over (order by a.k) n from a where {a}) x join c on c.k = x.v",
    "outer is a cte": "with x as materialized (select a.k, a.v from a where {a}) select x.k, c.v from x join c on c.k = x.v",
    "outer is a union": "select x.k, c.v from (select a.k, a.v from a where {a} union select b.k, b.v from b where {b}) x join c on c.k = x.v",
    "inner is a merge": "select b.k, x.v from b join (select a.k, a.v from a where {a} union all select p.k, p.v from p) x on x.k = b.k order by b.k",
    "merge of partition joins": "select p.k, a.v from p join a on a.k = p.k and {a} order by p.k",
    "merge of three joins": "select k, v from (select a.k, c.v from a join c on c.k = a.v where {a} union all select b.k, c.v from b left join c on c.k = b.v where {b} union all select p.k, a.v from p join a on a.k = p.k) x order by k",
    "drain, then a join": "select x.k / (x.k - 1501), b.w from (select a.k, c.v from c right join a on c.k = a.k) x left join b on b.k = x.v",
    "full, then a join": "select x.k / (x.k - 1501), b.w from (select a.k, c.v from c full join a on c.k = a.k) x left join b on b.k = x.v",
    "drain, then a filter": "select x.k from (select a.k, c.v from c right join a on c.k = a.k) x where x.k / (x.k - 1501) + coalesce(x.v, 0) > -9000",
    "drain of a raising probe": "select a.k, c.v from (select c.k, c.v from c where c.v / (c.v - 399) > -9000) c right join a on c.k = a.k",
    "drain in an arm": "select x.k / (x.k - 1501) from (select a.k from c right join a on c.k = a.k) x union all select b.k from b where {b}",
    "drain, semi": "select a.k / (a.k - 1501) from a where exists (select 1 from b where b.k = a.k and b.v >= 0)",
    "drain, anti": "select a.k / (a.k - 1501) from a where not exists (select 1 from c where c.k = a.k + 100)",
    "subplan in the tail": "select a.k / (a.k - 1501), (select max(c.v) from c where c.k = a.v) from c x right join a on x.k = a.k",
    "merge of plain and join": "select k, v from (select a.k, a.v from a where {a} union all select b.k, c.v from b join c on c.k = b.v where {b}) x order by k",
    "merge of left joins": "select k, v from (select a.k, c.v from a left join c on c.k = a.v where {a} union all select b.k, c.v from b left join c on c.k = b.v where {b}) x order by k",
    "merge of groups": "select k, n from (select a.k, count(*) n from a where {a} group by a.k union all select b.k, count(*) from b where {b} group by b.k) x order by k",
    "merge of ctes": "with x as materialized (select a.k from a where {a} order by a.k) select k from (select k from x union all select b.k from b where {b}) y order by k",
    "merge of subplans": "select k, s from (select a.k, (select max(c.v) from c where c.k = a.v) s from a where {a} union all select b.k, 0 from b where {b}) x order by k",
    "merge, raising column": "select k, q from (select a.k, a.k / (a.k - 1501) q from a join b on b.k = a.k union all select b.k, 0 from b where {b}) x order by k",
    "union of three": "select a.k from a join b on b.k = a.k where {a} union select b.k from b where {b} union select p.k from p",
    "sort": "select a.k from a where {a} order by a.w",
}
NO = lambda *names: tuple("enable_" + n for n in names)
FORCED = {
    "": (),
    "hash": NO("mergejoin", "nestloop", "sort"),
    "hash, sorts": NO("mergejoin", "nestloop", "hashagg", "indexscan", "indexonlyscan"),
    "merge": NO("hashjoin", "nestloop", "hashagg"),
    "merge, no sort": NO("hashjoin", "nestloop", "sort", "incremental_sort"),
    "nest": NO("hashjoin", "mergejoin"),
    "nest, no sort": NO("hashjoin", "mergejoin", "sort", "incremental_sort", "hashagg"),
    "nest, no material": NO("hashjoin", "mergejoin", "material", "memoize"),
    "seq": NO("indexscan", "indexonlyscan", "bitmapscan"),
}


def main():
    c = psycopg.connect(sys.argv[1], autocommit=True).pgconn

    def run(s):
        r = c.exec_(s.encode())
        f = r.error_field(pq.DiagnosticField.SQLSTATE)
        return f.decode() if f else f"{r.ntuples} rows"

    for s in SETUP.split(";"):
        run(s)
    run("set search_path = cur_raises")
    for (m, off), (n, q), side in itertools.product(FORCED.items(), SHAPES.items(), "ab"):
        if side == "b" and "{b}" not in q:
            continue
        t = {x: BAD["filter" if x == side or x == "p" else "none"].format(x=x) for x in "abp"}
        q = q.format(**t)
        for g in off:
            run(f"set {g} = off")
        steps = [run("begin"), run(f"declare c cursor for {q}"), run("fetch 3 from c"), run("fetch 3 from c"), run("rollback")]
        loop = run(f"do $$ declare r record; n int := 0; begin for r in {q} loop n := n + 1; exit when n = 3; end loop; end $$")
        for g in off:
            run(f"reset {g}")
        print(f"{m or 'any'} | {n} | {side} | declare {steps[1]} | fetch {steps[2]} | {steps[3]} | loop {loop}")


main()
