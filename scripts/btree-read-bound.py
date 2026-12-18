"""Compare ordered integer index reads to an independent multiset of keys."""
import psycopg


def check(db):
    db.execute("begin")
    try:
        db.execute("create temporary table bounds(k int, n int)")
        db.execute("""insert into bounds select case when i % 19 = 0 then null else i % 12001 - 6000 end,
                     case when i % 5 <> 0 then i end from generate_series(1, 60005) i""")
        db.execute("""insert into bounds values (-2147483648, 0), (2147483647, 1)""")
        db.execute("insert into bounds select 42, i from generate_series(1, 1600) i")
        db.execute("analyze bounds")
        db.execute("set local enable_seqscan = off")
        db.execute("set local enable_bitmapscan = off")
        db.execute("set local enable_sort = off")
        keys = [i % 12001 - 6000 for i in range(1, 60006) if i % 19]
        keys += [-(2**31), 2**31 - 1] + [42] * 1600
        keys.sort()
        db.execute("set local plan_cache_mode = force_generic_plan")
        for spec in ("k", "k desc", "k, n"):
            db.execute(f"create index bounds_idx on bounds({spec})")
            for desc in (False, True):
                order = "desc" if desc else "asc"
                src = keys[::-1] if desc else keys
                sql = f"select k from bounds where k >= %s::int order by k {order} limit 17"
                plan = db.execute("explain (format json) " + sql, (0,)).fetchone()[0][0]["Plan"]
                assert plan["Plans"][0]["Node Type"] in ("Index Scan", "Index Only Scan")
                for x in (-(2**31), -5999, -5, 0, 41, 42, 43, 3117, 6001, 2**31 - 1):
                    for op, pred in ((">=", lambda i: i >= x), ("<", lambda i: i < x),
                                     ("=", lambda i: i == x), (">", lambda i: i > x),
                                     ("<=", lambda i: i <= x)):
                        q = sql.replace(">=", op)
                        got = db.execute(q, (x,), prepare=True).fetchall()
                        assert got == [(i,) for i in src if pred(i)][:17], (spec, order, x, op)
            assert db.execute("select count(*) from bounds where k is null").fetchone() == (60005 // 19,)
            assert db.execute("select count(*) from bounds where k = 42").fetchone() == (keys.count(42),)
            if spec == "k, n":
                assert db.execute("select n from bounds where k = 42 and n = 4").fetchall() == [(4,)]
            db.execute("drop index bounds_idx")
    finally:
        db.execute("rollback")


if __name__ == "__main__":
    with psycopg.connect(autocommit=True) as conn:
        check(conn)
    print("Integer bounds, duplicates, nulls and scan directions passed")
