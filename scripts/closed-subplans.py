"""Run under testplanner on an isolated database. All state is temporary."""

import json
import psycopg


def check(c):
    def fail(query, code):
        c.execute("savepoint closed_bad")
        try:
            c.execute(query, (), prepare=False).fetchall()
        except psycopg.Error as e:
            assert e.sqlstate == code, (e.sqlstate, code)
            c.execute("rollback to savepoint closed_bad")
        else:
            raise AssertionError(("missing expected error", code))
        c.execute("release savepoint closed_bad")

    c.execute("begin isolation level serializable")
    try:
        c.execute("set local statement_timeout='5s'")
        c.execute("create temporary sequence closed_calls start 10")
        c.execute("create temporary table closed_left(i int, body text)")
        c.execute("create temporary table closed_right(k int, amount int)")
        c.execute("insert into closed_left values (1,'z'),(2,'a'),(3,null)")
        c.execute("insert into closed_right values (1,7),(1,3),(3,null)")
        c.execute("set local plan_cache_mode=force_custom_plan")
        base = """select l.i, l.body, (select sum(t.amount) from closed_right t where t.k=l.i) as total
                  from closed_left l where """
        false_case = base + "false order by i limit 5"
        explain = c.execute("explain (format json) " + false_case).fetchone()[0]
        if isinstance(explain, (str, bytes)):
            explain = json.loads(explain)

        def visit(plan):
            yield plan
            for p in plan.get("Plans", []):
                yield from visit(p)

        nodes = list(visit(explain[0]["Plan"]))
        assert any("One-Time Filter" in n for n in nodes) and any(
            n.get("Parent Relationship") == "SubPlan" for n in nodes
        )
        for binary in (False, True):
            cur = c.execute(false_case, (), prepare=False, binary=binary)
            assert [(d.name, d.type_code) for d in cur.description] == [("i", 23), ("body", 25), ("total", 20)]
            assert cur.fetchall() == [] and cur.rowcount == 0 and cur.statusmessage == "SELECT 0"
        for order in ("asc", "desc"):
            q = base + "false order by (l.i is null) " + order + ", l.body, i limit 5"
            assert c.execute(q, (), prepare=False).fetchall() == []
            q = base + "true order by (l.i is null) " + order + ", l.body, i limit 5"
            assert c.execute(q, (), prepare=False).fetchall() == [(2, "a", None), (1, "z", 10), (3, None, None)]
        for mode in ("force_generic_plan", "force_custom_plan"):
            c.execute("set local plan_cache_mode=" + mode)
            for on in [False, True, None, True, False]:
                cur = c.execute(base + "%s::boolean order by i limit 5", (on,), prepare=True)
                assert cur.fetchall() == ([(1, "z", 10), (2, "a", None), (3, None, None)] if on else [])
        c.execute("set local plan_cache_mode=force_custom_plan")
        sub = """select l.i, (select nextval('pg_temp.closed_calls') / (l.i - t.k)
                  from closed_right t where t.k=l.i limit 1) from closed_left l where """
        assert c.execute(sub + "false order by i limit 5", (), prepare=False).fetchall() == []
        assert c.execute("select nextval('pg_temp.closed_calls')").fetchone() == (10,)
        fail(sub + "true order by i limit 5", "22012")
        assert c.execute("select nextval('pg_temp.closed_calls')").fetchone() == (12,)
        fail(base + "false order by i limit -1", "2201W")
        fail(base + "false order by i limit 2 offset -1", "2201X")
        assert (
            c.execute(base + "false order by i limit nextval('pg_temp.closed_calls')", (), prepare=False).fetchall()
            == []
        )
        assert c.execute("select nextval('pg_temp.closed_calls')").fetchone() == (14,)
        # Empty input still produces a single row for a global aggregate.
        assert c.execute("select count(*) from (" + false_case + ") z limit 1", (), prepare=False).fetchall() == [(0,)]
        print("closed projection, metadata, rebinding, effects, limits, aggregate passed")
    finally:
        c.execute("rollback")


with psycopg.connect(autocommit=True, prepare_threshold=None) as c:
    check(c)
