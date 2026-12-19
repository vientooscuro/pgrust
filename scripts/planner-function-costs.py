"""Check qualifier costs and pg_proc invalidation in one isolated session."""

import hashlib
import json
import re

import psycopg


def plan(db, sql):
    report = db.execute("explain (costs on, verbose, format json) " + sql, prepare=False).fetchone()[0]
    if isinstance(report, str):
        report = json.loads(report)
    return report[0]["Plan"]


def check(db):
    run = db.execute
    run("begin")
    try:
        run("set local statement_timeout = '10s'")
        run("set local cpu_operator_cost = 0.0025")
        run("create temporary table qprice(i int primary key, j int, weight int)")
        run("insert into qprice select i, i%31, nullif(i%5,0) from generate_series(1,480) g(i)")
        run("analyze qprice")
        run("""create function pg_temp.qfee(n int) returns int
               language plpgsql strict immutable cost 1 as $$ begin return n + 1; end $$""")
        run("""create function pg_temp.qset(n int) returns setof int
               language plpgsql strict stable cost 10 rows 3 as $$
               begin return next n; return next n + 1; end $$""")
        scalar = "select pg_temp.qfee(i) from qprice where pg_temp.qfee(j) > 4"
        srf = "select * from pg_temp.qset(9)"

        def estimates():
            return float(plan(db, scalar)["Total Cost"]), int(plan(db, srf)["Plan Rows"])

        low = estimates()
        assert low[1] == 3 and estimates() == low, low
        run("savepoint changed")
        run("alter function pg_temp.qfee(int) cost 200")
        run("alter function pg_temp.qset(int) rows 67")
        high = estimates()
        assert high[0] > low[0] and high[1] == 67 and high == estimates(), (low, high)
        run("rollback to savepoint changed")
        run("release savepoint changed")
        assert estimates() == low, (low, estimates())
        run("set local cpu_operator_cost = 0.0125")
        assert estimates()[0] > low[0], low
        run("set local cpu_operator_cost = 0.0025")
        assert estimates() == low
        assert run("select * from pg_temp.qset(9) order by 1").fetchall() == [(9,), (10,)]
        queries = [
            (
                "select i, weight from qprice where j <> 7 and weight > 2 and i <= 30 order by i",
                [(i, i % 5) for i in range(1, 31) if i % 31 != 7 and i % 5 > 2],
            ),
            (
                "select a.i,b.j from qprice a left join qprice b on b.i=a.j where a.i <= 40 order by a.i",
                [(i, i % 31 or None) for i in range(1, 41)],
            ),
            (
                "select i from qprice where array[j,i%3] = array[1,1] order by i",
                [(i,) for i in range(1, 481) if i % 31 == 1 and i % 3 == 1],
            ),
            (
                "select i from qprice where abs(j-4) < 2 and weight is distinct from 2 order by i",
                [(i,) for i in range(1, 481) if abs(i % 31 - 4) < 2 and i % 5 != 2],
            ),
            (
                "select pg_temp.qfee(i) from qprice where pg_temp.qfee(j) > 4 and i < 18 order by i",
                [(i + 1,) for i in range(1, 18) if i % 31 > 3],
            ),
        ]
        h = hashlib.sha256()
        for sql, expected in queries:
            explained = plan(db, sql)
            assert run(sql, prepare=False).fetchall() == expected
            encoded = re.sub(r"pg_temp_\d+", "pg_temp", json.dumps(explained, sort_keys=True))
            h.update(encoded.encode())
        for mode in ("force_generic_plan", "force_custom_plan"):
            run("set local plan_cache_mode = " + mode)
            for lo in (2, None, 15, 7, 15, 2):
                expected = [(i,) for i in range(1, 481) if lo is not None and i % 31 == lo and i % 5]
                got = run(
                    "select i from qprice where j=%s::int and weight is not null order by i",
                    (lo,),
                    prepare=True,
                ).fetchall()
                assert got == expected
        print("ok function costs, srf rows, rollback, guc and qualifier plans", h.hexdigest()[:20])
    finally:
        run("rollback")


if __name__ == "__main__":
    with psycopg.connect(autocommit=True, prepare_threshold=None) as db:
        check(db)
