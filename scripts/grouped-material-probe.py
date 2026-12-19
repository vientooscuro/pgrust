"""Isolated serializable regression for materialized grouped joins."""

import psycopg
from collections import defaultdict


def tree(plan):
    yield plan
    for p in plan.get("Plans", ()):
        yield from tree(p)


def check(c):
    c.execute("begin isolation level serializable")
    try:
        for v in (
            "enable_mergejoin=off",
            "enable_hashjoin=off",
            "enable_hashagg=off",
            "max_parallel_workers_per_gather=0",
            "statement_timeout='6s'",
            "enable_memoize=off",
            "enable_bitmapscan=off",
            "enable_material=on",
            "work_mem='64kB'",
            "plan_cache_mode=force_generic_plan",
        ):
            c.execute("set local " + v)
        c.execute("create temporary table grouped_outer(id int primary key, kind int, owner int)")
        c.execute("create temporary table grouped_dim(id int primary key, needle text)")
        c.execute("create temporary table grouped_event(id int primary key, dim int, ordinal int, note text)")
        c.execute("create temporary table grouped_link(event int,owner int,active boolean)")
        c.execute("create index on grouped_outer(kind)")
        c.execute("create index on grouped_event(note,dim)")
        c.execute("create index on grouped_link(event)")
        c.execute(
            "insert into grouped_outer select i, i%400, case when i%7<>0 then i%8 end from generate_series(1,4200) s(i)"
        )
        c.execute(
            "insert into grouped_dim select i, case when i=7 then 'open' else 'closed' end from generate_series(0,32) s(i)"
        )
        c.execute(
            "insert into grouped_event select i,i%33,i%23,case when i%20=0 then 'often' else 'other' end from generate_series(1,2500) s(i)"
        )
        c.execute("insert into grouped_link select 1+i%2500, i%7, i%3<>0 from generate_series(0,9999) s(i)")
        for t in ("outer", "dim", "event", "link"):
            c.execute("analyze grouped_" + t)
        # Keep the estimates identical for a present and a missing filter.
        c.execute("delete from grouped_outer where kind=92")
        q = """select x.id, m.n from grouped_outer x
               left join (
                  select h.owner, count(h.ordinal) n
                  from (select l.owner,e.ordinal,e.note from grouped_dim d
                        join grouped_event e on e.dim=d.id
                        join grouped_link l on l.event=e.id
                        where d.needle='open' and l.active and e.note='often' and e.ordinal is not null
                        group by l.owner,e.ordinal,e.note) h
                  group by h.owner
               ) m on x.owner=m.owner
               where x.kind=%s::integer
               order by x.owner nulls last,x.id limit 42"""
        exp = defaultdict(set)
        for i in range(10000):
            event = 1 + i % 2500
            if event % 33 == 7 and event % 20 == 0 and i % 3:
                exp[i % 7].add(event % 23)

        def expected(v, changed=False):
            keys = [i for i in range(1, 4201) if i % 400 == v and v != 92]
            keys.sort(key=lambda i: (i % 7 == 0, i % 8 if i % 7 else 0, i))
            return [(i, None if changed or i % 7 == 0 or i % 8 not in exp else len(exp[i % 8])) for i in keys][:42]

        assert expected(92) == [] and any(n is not None for _, n in expected(1))
        for mode in ("force_generic_plan", "force_custom_plan"):
            c.execute("set local plan_cache_mode=" + mode)
            e = c.execute(
                "explain (analyze,timing off,summary off,buffers,format json) " + q, (92,), prepare=False
            ).fetchone()[0][0]["Plan"]
            candidates = [
                n
                for n in tree(e)
                if n["Node Type"] == "Materialize"
                and any(m["Node Type"] == "Group" for m in tree(n))
                and any(m["Node Type"] == "Aggregate" for m in tree(n))
            ]
            print(
                mode,
                "grouped_material",
                len(candidates),
                "empty_blocks",
                sum(e.get(k, 0) for k in ("Shared Hit Blocks", "Local Hit Blocks", "Local Read Blocks")),
            )
            assert len(candidates) == 1, "expected sorted count over a materialized group"
            scan = next(n for n in tree(e) if n.get("Relation Name") == "grouped_outer")
            assert scan["Node Type"] == "Index Scan"
            planned = int(scan["Plan Rows"])
            assert 1 < planned < 42
            for j, t in enumerate((92, 1, None, 29, 92, 1)):
                assert c.execute(q, (t,), prepare=True, binary=bool(j % 2)).fetchall() == expected(t), j
            c.execute("savepoint links")
            c.execute("update grouped_dim set needle='closed' where id=7")
            assert c.execute(q, (1,), prepare=True).fetchall() == expected(1, True)
            c.execute("rollback to savepoint links")
            c.execute("release savepoint links")
            assert c.execute(q, (1,), prepare=True).fetchall() == expected(1)
        with c.cursor(name="grouped_cursor") as portal:
            portal.execute(q, (3,))
            assert portal.fetchmany(1) == expected(3)[:1]
            assert portal.fetchmany(8) == expected(3)[1:9]
        # The row estimate equals the page or exceeds it by one. The
        # latter and a range must still return the same visible rows.
        for count in (planned, planned - 1):
            bounded = q.replace("limit 42", "limit " + str(count))
            for value in (92, 1):
                assert c.execute(bounded, (value,), prepare=True).fetchall() == expected(value)[:count]
        interval = q.replace("where x.kind=", "where x.kind>=")
        for value in (400, 399):
            assert c.execute(interval, (value,), prepare=False).fetchall() == expected(value)
        bad = q.replace("e.ordinal is not null", "e.ordinal is not null and 1/(e.ordinal-e.ordinal)=0")
        assert c.execute(bad, (92,), prepare=True).fetchall() == []
        c.execute("savepoint may_raise")
        try:
            c.execute(bad, (1,), prepare=True).fetchall()
        except psycopg.Error as err:
            assert err.sqlstate == "22012", err.sqlstate
            c.execute("rollback to savepoint may_raise")
        else:
            raise AssertionError("missing reachable division by zero")
        assert c.execute(q, (1,), prepare=True).fetchall() == expected(1)
        print("empty and nonempty, repeated keys, NULL, cursor, page boundary, range, errors and rollback passed")
    finally:
        c.execute("rollback")


with psycopg.connect(autocommit=True, prepare_threshold=None) as c:
    check(c)
