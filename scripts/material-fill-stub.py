"""A pulled Material over an ordinary heap must remain lazy and rewindable."""

from uuid import uuid4
import psycopg


def check(c):
    a, b = ("reader_" + uuid4().hex for _ in range(2))
    c.execute("begin")
    try:
        for knob in (
            "statement_timeout='6s'",
            "enable_material=on",
            "enable_hashjoin=off",
            "enable_mergejoin=off",
            "plan_cache_mode=force_generic_plan",
        ):
            c.execute("set local " + knob)
        c.execute(f"create table {a}(i int, k int)")
        c.execute(f"create table {b}(k int, n int, t text)")
        c.execute(f"insert into {a} select i, i%5 from generate_series(1,43) s(i)")
        c.execute(f"insert into {b} values (1,1,'x'),(1,2,null),(2,3,'y'),(3,4,'z'),(null,5,'q')")
        for name in (a, b):
            c.execute(f"analyze {name}")
        q = f"""select a.i, b.n, b.t from {a} a left join {b} b on a.k=b.k
              where a.i>=%s::int order by a.i,b.n nulls last limit 28"""

        def expected(lo):
            matches = {1: [(1, "x"), (2, None)], 2: [(3, "y")], 3: [(4, "z")]}
            return (
                [(i, n, t) for i in range(lo, 44) for n, t in matches.get(i % 5, [(None, None)])][:28]
                if lo is not None
                else []
            )

        def tree(n):
            yield n
            for m in n.get("Plans", ()):
                yield from tree(m)

        plan = c.execute("explain (format json) " + q, (1,)).fetchone()[0][0]["Plan"]
        mat = sum(
            n["Node Type"] == "Materialize" and n["Plans"][0]["Node Type"] == "Seq Scan" for n in tree(plan)
        )
        assert mat, "test requires a materialized sequential scan"
        for lo in (1, 40, 44, None, 5, 1):
            assert c.execute(q, (lo,), prepare=True, binary=True).fetchall() == expected(lo)
        with c.cursor(name="reader_check") as cur:
            cur.execute(q, (1,))
            assert cur.fetchmany(1) + cur.fetchmany(2) + cur.fetchall() == expected(1)
        # On an empty outer the inner never opens. On a hit it must raise.
        error = q.replace("a.k=b.k", "a.k=b.k and 1/(b.n-1)>=0")
        assert c.execute(error, (44,), prepare=True).fetchall() == []
        c.execute("savepoint inner_error")
        try:
            c.execute(error, (1,), prepare=True).fetchall()
            raise AssertionError("missing division by zero")
        except psycopg.Error as exc:
            assert exc.sqlstate == "22012", exc.sqlstate
        finally:
            c.execute("rollback to savepoint inner_error")
            c.execute("release savepoint inner_error")
        assert c.execute(q, (1,), prepare=True).fetchall() == expected(1)
    finally:
        c.execute("rollback")


if __name__ == "__main__":
    with psycopg.connect(autocommit=True, prepare_threshold=None) as c:
        check(c)
    print("material, duplicate, null, partial fetch, delayed error and recovery ok")
