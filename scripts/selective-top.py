"""Check page boundaries on a filtered scan with a cached row limit."""
import psycopg


def check(db):
    db.execute("set local statement_timeout = '15s'")
    db.execute("set local max_parallel_workers_per_gather = 4")
    db.execute("set local work_mem = '8MB'")
    db.execute("create temp table hits(i int, flag bool, label text collate \"C\", padding text)")
    db.execute("""
        insert into hits
        select i, i % 4093 = 0, case when i % 5 <> 0 then lpad((i % 37)::text, 3, '0') end,
               repeat('x', 128)
        from generate_series(1, 49000) as s(i)
    """)
    db.execute("analyze hits")
    pairs = [(i, str(i % 37).zfill(3) if i % 5 else None) for i in range(1, 49001)]
    pairs.sort(key=lambda item: (item[1] is not None, item[1], -item[0]))
    page = """select i, label from hits where flag = %s
          order by label nulls first, i desc limit %s offset %s"""
    for mode in ("force_custom_plan", "force_generic_plan"):
        db.execute("set local plan_cache_mode = " + mode)
        for flag, count, offset in ((True, 50, 0), (False, 50, 0), (True, 2, 3),
                                    (False, 7, 14), (True, 0, 0), (True, 50, 0)):
            expected = [x for x in pairs if (x[0] % 4093 == 0) == flag]
            got = db.execute(page, (flag, count, offset), prepare=True).fetchall()
            assert got == expected[offset:offset + count], (mode, flag, count, offset)

    # The planner still expects eleven matches. A much larger result must
    # respect every explicit key even when local runs have already been cut.
    db.execute("update hits set flag = true where i % 4 = 0")
    expected = [x for x in pairs if x[0] % 4093 == 0 or x[0] % 4 == 0]
    got = db.execute("""select i, label from hits where flag
        order by label nulls first, i desc limit 31 offset 11""").fetchall()
    assert got == expected[11:42]
    db.rollback()


if __name__ == "__main__":
    with psycopg.connect() as conn:
        check(conn)
