"""A page estimate must not terminate the input scan or change error visibility."""

import psycopg


def check(db):
    db.execute("begin")
    try:
        db.execute("set local statement_timeout = '8s'")
        db.execute("set local max_parallel_workers_per_gather = 0")
        db.execute("set local enable_hashjoin = off")
        db.execute("set local enable_mergejoin = off")
        db.execute("set local enable_bitmapscan = off")
        db.execute("set local plan_cache_mode = force_generic_plan")
        db.execute("create temporary table stream_rows(id int primary key, k int, seq int)")
        db.execute("create index on stream_rows(k)")
        db.execute("create temporary table stream_names(id int primary key, label text)")
        db.execute("""insert into stream_rows
                      select i, case when i <= 8192 then i / 16 else 999 end, i
                      from generate_series(1, 8224) i""")
        db.execute("insert into stream_names select i, 'n' || i from generate_series(8193, 8224, 2) i")
        db.execute("analyze stream_rows")
        db.execute("analyze stream_names")

        # Rebinding can move the first match all the way to the end.
        scan = "select seq from stream_rows where seq >= %s::int"
        for suffix in (" limit 5", " order by id limit 5"):
            for key in (1, 8222, 8225, None, 8224, 1):
                rows = db.execute(scan + suffix, (key,), prepare=True).fetchall()
                n = 0 if key is None else max(0, min(5, 8225-key))
                assert len(rows) == n and all(i >= key for (i,) in rows)
                if n < 5 or "order by" in suffix:
                    assert sorted(rows) == [(i,) for i in range(key or 0, (key or 0)+n)]

        db.execute("set local enable_seqscan = off")
        lookup = """select r.id, n.label from stream_rows r left join stream_names n on n.id=r.id
                    where r.k=%s::int and r.seq>0 order by r.seq desc offset 2 limit 4"""
        for key in (999, 3, None, -1, 999):
            top = {999: 8224, 3: 63}.get(key)
            expected = [] if top is None else [
                (i, f"n{i}" if i >= 8193 and i % 2 else None) for i in range(top-2, top-6, -1)]
            assert db.execute(lookup, (key,), prepare=True).fetchall() == expected

        # The estimate cannot bound a re-used scan after unanalysed growth.
        db.execute("insert into stream_rows select i, 999, i from generate_series(8225, 16384) i")
        assert db.execute(lookup, (999,), prepare=True).fetchall() == [
            (i, None) for i in range(16382, 16378, -1)]
        inner = """select r.id from stream_rows r join stream_names n on n.id=r.id
                   where r.seq>0 order by r.id limit 2 offset 4"""
        assert db.execute(inner).fetchall() == [(8201,), (8203,)]

        expr = "select 1/(seq-%s::int) from stream_rows where seq>0 order by id limit 1"
        assert db.execute(expr, (2,), prepare=True).fetchall() == [(-1,)]
        db.execute("savepoint before_fault")
        try:
            db.execute(expr, (1,), prepare=True).fetchall()
        except psycopg.errors.DivisionByZero:
            db.execute("rollback to before_fault")
        else:
            raise AssertionError("missing division by zero in the page")
        assert db.execute(expr, (2,), prepare=True).fetchall() == [(-1,)]
    finally:
        db.execute("rollback")


with psycopg.connect(autocommit=True, prepare_threshold=None) as db:
    check(db)
print("streaming page, rebind, offset, lookup, growth, errors and recovery passed")
