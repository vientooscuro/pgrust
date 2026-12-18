"""Check left-join continuations with matched, null and repeated lookup keys."""
import psycopg


def check(db):
    db.execute("begin")
    try:
        db.execute("set local enable_hashjoin = off")
        db.execute("set local enable_mergejoin = off")
        db.execute("set local enable_seqscan = off")
        db.execute("create temporary table entries (id int primary key, fk int)")
        db.execute("create temporary table names (id int primary key, label text, rank int)")
        db.execute("create temporary table ranks (id int primary key, score int)")
        db.execute("""insert into entries
                      select n, case when n % 4 = 0 then null else n % 5 end
                      from generate_series(1, 90) n""")
        db.execute("insert into names values (0, 'p', 2), (1, 'q', null), (3, null, 5)")
        db.execute("insert into ranks values (2, 7), (4, 9)")
        db.execute("analyze entries")
        db.execute("analyze names")
        db.execute("analyze ranks")
        query = """select e.id, n.id, n.label, coalesce(n.label, 'missing') || e.id::text,
                          r.score, case when n.id is null then -1 else coalesce(r.score, 0) end
                   from entries e left join names n on n.id = e.fk
                                  left join ranks r on r.id = n.rank
                   order by e.id"""

        def expanded(i):
            key = i % 5 if i % 4 else None
            match = key if key in (0, 1, 3) else None
            label = {0: "p", 1: "q"}.get(match)
            score = 7 if match == 0 else None
            return (i, match, label, (label or "missing") + str(i), score, -1 if match is None else score or 0)

        expected = list(map(expanded, range(1, 91)))
        for size, skip in ((1, 0), (0, 3), (32, 32), (50, 1), (64, 0), (65, 0), (90, 0)):
            got = db.execute(query + f" limit {size} offset {skip}", prepare=False).fetchall()
            assert got == expected[skip:skip + size], (size, skip)
        clipped = """select e.id, case when n.id is null then 10/(2-e.id) else n.id end
                     from entries e left join names n on n.id = e.fk order by e.id"""
        assert db.execute(clipped + " limit 1").fetchall() == [(1, 1)]
        db.execute("savepoint before_error")
        try:
            db.execute(clipped + " limit 2").fetchall()
        except psycopg.errors.DivisionByZero:
            db.execute("rollback to savepoint before_error")
        else:
            raise AssertionError("second row must raise 22012")
        db.execute("set local plan_cache_mode = force_generic_plan")
        for size in (60, 4, 90):
            assert db.execute(query + " limit %s", (size,), prepare=True).fetchall() == expected[:size]
    finally:
        db.execute("rollback")


if __name__ == "__main__":
    with psycopg.connect(autocommit=True) as conn:
        check(conn)
    print("Left lookup page checks passed")
