"""Check short indexed pages over unique LEFT lookups and nearby fallbacks."""

import psycopg


def check(c):
    c.execute("begin")
    try:
        for setting in ("enable_seqscan", "enable_bitmapscan", "enable_hashjoin", "enable_mergejoin"):
            c.execute("set local " + setting + "=off")
        c.execute("set local statement_timeout='5s'")
        c.execute("set local plan_cache_mode=force_generic_plan")
        c.execute("create temporary table page_base(i int primary key,k int,v text)")
        c.execute("create temporary table page_left(k int primary key,v text)")
        c.execute("create temporary table page_other(k int primary key,v text)")
        c.execute("""insert into page_base select i,i%19,'r'||i::text from generate_series(1,373)i""")
        c.execute("""insert into page_left select k,'л'||k::text from generate_series(0,18)k""")
        c.execute("""insert into page_other select k,'q'||k::text from generate_series(0,18)k""")
        for table in ("page_base", "page_left", "page_other"):
            c.execute("analyze " + table)

        def query(count=63, skip=1, rev=False, extra="", condition=""):
            cmp, direction = ("<=", "desc") if rev else (">=", "asc")
            return f"""select a.i,a.v,b.v,c.v{extra}
                    from page_base a left join page_left b on b.k=a.k
                    left join page_other c on a.k=c.k and a.i<>18
                    where a.i {cmp} %s::int {condition}
                    order by a.i {direction} limit {count} offset {skip}"""

        def oracle(start, changed, count=63, skip=1, rev=False, filtered=False):
            if start is None:
                return []
            ns = range(min(start, 373), 0, -1) if rev else range(max(1, start), 374)
            out = []
            for i in ns:
                if filtered and i < 309:
                    continue
                k = i % 19
                absent = changed and i % 13 == 0
                out.append(
                    (
                        i,
                        None if changed and i % 5 == 0 else "r" + str(i),
                        None if absent or (changed and k in (3, 4)) else "л" + str(k),
                        None if absent or i == 18 else "q" + str(k),
                    )
                )
            return out[skip : skip + count]

        def test(start, changed, count=63, skip=1, rev=False):
            got = c.execute(query(count, skip, rev), (start,), binary=changed, prepare=True).fetchall()
            assert got == oracle(start, changed, count, skip, rev), "index page mismatch"

        test(1, False)
        test(373, False, 1, 0)
        c.execute("update page_base set k=case when i%13<>0 then k end,v=case when i%5<>0 then v end")
        c.execute("update page_left set v=null where k=3")
        c.execute("delete from page_left where k=4")
        for start in (1, 301, 372, 373, 374, None, 3):
            test(start, True)
            test(start, True, 64, 0, True)
        for n in (0, 1, 64, 65):
            test(4, True, n, 0)
        test(2, True, 2, 63)
        # A filter below the page can reject far more rows than its count.
        assert c.execute(query(condition="and mod(a.i,1000)>=309"), (1,), prepare=True).fetchall() == oracle(
            1, True, filtered=True
        )
        # Preserve the exact number of reached volatile and failing projections.
        c.execute("create temporary sequence page_sequence")
        with c.cursor(name="page_cursor") as cur:
            cur.execute(query(64, 0, extra=",nextval('page_sequence')"), (27,))
            rows = cur.fetchmany(1) + cur.fetchmany(7) + cur.fetchmany(55) + cur.fetchall()
        assert [r[:-1] for r in rows] == oracle(27, True, 64, 0)
        assert [r[-1] for r in rows] == list(range(1, 65))
        assert c.execute("select currval('page_sequence')").fetchone() == (64,)
        bad = query(64, 0, extra=",case when a.i=65 then 1/(a.i-65) end")
        c.execute(bad, (1,), prepare=True).fetchall()
        c.execute("savepoint reached")
        try:
            c.execute(bad, (2,), prepare=True).fetchall()
            raise AssertionError("missing division error")
        except psycopg.Error as exc:
            assert exc.sqlstate == "22012", exc.sqlstate
            c.execute("rollback to savepoint reached")
    finally:
        c.execute("rollback")


try:
    with psycopg.connect(autocommit=True, prepare_threshold=None) as c:
        check(c)
except psycopg.Error as e:
    raise SystemExit("sqlstate " + str(e.sqlstate)) from None
print("short LEFT pages, two directions, NULL, fallback, binds, partial fetch, effects ok")
