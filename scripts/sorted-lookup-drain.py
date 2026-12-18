"""A page sorted above four left lookups must consider all qualifying inputs."""

import psycopg


def check(db):
    db.execute("begin")
    try:
        db.execute("set local statement_timeout = '5s'")
        db.execute("set local enable_seqscan = off")
        db.execute("set local enable_bitmapscan = off")
        db.execute("set local enable_mergejoin = off")
        db.execute("set local enable_hashjoin = off")
        db.execute("set local plan_cache_mode = force_generic_plan")
        db.execute("create temporary table join_src_a(i int primary key, k int, live boolean, t text)")
        db.execute("create temporary table join_src_b(k int primary key, v int)")
        db.execute("""insert into join_src_a select i,case when i%13<>0 then i%17 end,
                      case when i%7<>0 then i%11<>0 end,case when i%3<>0 then 'Я'||i::text end
                      from generate_series(1,349) i""")
        db.execute("""insert into join_src_b select i,case when i%5<>0 then i*3 end
                      from generate_series(0,16) i where i<>8""")
        db.execute("analyze join_src_a")
        db.execute("analyze join_src_b")

        def sql(limit=50, skip=3, extra=""):
            return f"""select a.i,a.t,b.v,c.v,d.v,e.v{extra} from join_src_a a
                 left join join_src_b b on b.k=a.k
                 left join join_src_b c on c.k=(a.k+1)%%17
                 left join join_src_b d on d.k=(a.k+2)%%17
                 left join join_src_b e on e.k=(a.k+3)%%17
                 where a.i>=%s::int and a.i<=%s::int and a.live
                 order by e.v desc nulls first,a.i desc limit {limit} offset {skip}"""

        def expected(lo, hi, limit=50, skip=3):
            def val(i, j):
                k = (i + j) % 17
                return None if i % 13 == 0 or k % 5 == 0 or k == 8 else 3 * k

            source = range(max(1, lo), min(349, hi) + 1) if lo is not None else ()
            rows = [
                (i, "Я" + str(i) if i % 3 else None, *(val(i, j) for j in range(4)))
                for i in source
                if i % 7 and i % 11
            ]
            rows.sort(key=lambda r: (r[-1] is None, r[-1] or 0, r[0]), reverse=True)
            return rows[skip : skip + limit]

        seen = set()

        def plans(p):
            seen.add(p["Node Type"])
            return int(p["Node Type"] == "Nested Loop" and p.get("Join Type") == "Left") + sum(
                map(plans, p.get("Plans", ()))
            )

        plan = db.execute("explain (format json) " + sql(), (1, 349)).fetchone()[0][0]["Plan"]
        n = plans(plan)
        assert n >= 4 and "Index Scan" in seen and {"Sort", "Incremental Sort"} & seen
        for lo, hi in ((1, 349), (50, 112), (50, 113), (50, 114), (344, 349), (8, 5), (None, 80), (1, 349)):
            assert db.execute(sql(), (lo, hi), binary=True, prepare=True).fetchall() == expected(lo, hi)
        for n in (0, 61, 62):
            assert db.execute(sql(n), (2, 322), prepare=True).fetchall() == expected(2, 322, n)
        with db.cursor(name="joined_page") as cur:
            cur.execute(sql(), (5, 349))
            rows = cur.fetchmany(1) + cur.fetchmany(7) + cur.fetchall()
            assert rows == expected(5, 349)
        divisor = sql(skip=0, extra=",case when a.i=338 then 1/(a.i-338) end")
        db.execute(divisor, (1, 335), prepare=True).fetchall()
        db.execute("savepoint badrow")
        try:
            db.execute(divisor, (1, 349), prepare=True).fetchall()
            raise AssertionError("missing reached division error")
        except psycopg.Error as exc:
            assert exc.sqlstate == "22012", exc.sqlstate
            db.execute("rollback to savepoint badrow")
    finally:
        db.execute("rollback")


try:
    with psycopg.connect(autocommit=True, prepare_threshold=None) as c:
        check(c)
except psycopg.Error as exc:
    raise SystemExit("sqlstate " + str(exc.sqlstate)) from None
print("ordered page after left lookups, full scan, NULL, binds, cursor and reached error ok")
