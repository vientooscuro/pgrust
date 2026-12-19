"""Scalar driver with a correlated, repeated unique inner. Use on isolated copies only."""

import psycopg


def walk(n):
    yield n
    for q in n.get("Plans", ()):
        yield from walk(q)


def check(db):
    db.execute("begin isolation level serializable")
    try:
        for setting in (
            "enable_hashjoin=off",
            "enable_mergejoin=off",
            "enable_memoize=on",
            "enable_bitmapscan=off",
            "statement_timeout='5s'",
            "plan_cache_mode=force_generic_plan",
        ):
            db.execute("set local " + setting)
        db.execute("create temporary table reader_customer(k int primary key)")
        db.execute("create temporary table reader_log(owner int, kind int)")
        db.execute("create temporary table reader_label(k int primary key, v int)")
        db.execute("create index on reader_log(owner)")
        db.execute("insert into reader_customer select i from generate_series(1,4096) as g(i)")
        db.execute("""insert into reader_log
                         select 1 + i/40, case when i%5<>0 then i%5-1 end from generate_series(0,10239) as g(i)""")
        db.execute(
            "insert into reader_label select i, case when i<>2 then i*5 end from generate_series(1,8192) as g(i)"
        )
        for t in ("customer", "log", "label"):
            db.execute("analyze reader_" + t)
        width = 32
        cols = ", ".join("case when c.k<%d then -c.k else c.k+%d end" % (j, j) for j in range(width))
        q = (
            """select c.k,
               (select sum(coalesce(l.v,-1)) from reader_log h
                  left join reader_label l on l.k=h.kind where h.owner=c.k),
               """
            + cols
            + " from reader_customer c where c.k=%s::integer limit 50"
        )
        e = db.execute("explain (format json) " + q, (1,), prepare=False).fetchone()[0][0]["Plan"]
        hits = sum(
            n["Node Type"] == "Memoize"
            and any(s["Node Type"] in ("Index Scan", "Index Only Scan") for s in n.get("Plans", ()))
            for n in walk(e)
        )
        print("memoized indexed readers", hits)

        # Each bucket repeats eight times. NULL, 0 and 2 contribute -1.
        def expected(i, v):
            if not i:
                return []
            return [(i, 8 * (v + 15 - 3) if i <= 256 else None, *(-i if i < j else i + j for j in range(width)))]

        for step, i in enumerate((0, 1, 22, None, 270, 1)):
            assert db.execute(q, (i,), prepare=True, binary=bool(step % 2)).fetchall() == expected(i, 5), step
        db.execute("savepoint mutation")
        db.execute("update reader_label set v=24 where k=1")
        assert db.execute(q, (1,), prepare=True).fetchall() == expected(1, 24)
        db.execute("rollback to savepoint mutation")
        assert db.execute(q, (1,), prepare=True).fetchall() == expected(1, 5)
        print("correlated scalar, duplicate keys, empty and NULL, changed input and rollback passed")
    finally:
        db.execute("rollback")


with psycopg.connect(autocommit=True, prepare_threshold=None) as db:
    check(db)
