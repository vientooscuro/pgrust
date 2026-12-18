"""Exercise mixed native and hosted aggregate numbering on one serial plan."""
from datetime import datetime
from decimal import Decimal

import psycopg


def check(db):
    db.execute("begin")
    try:
        db.execute("set local max_parallel_workers_per_gather = 0")
        db.execute("set local plan_cache_mode = force_generic_plan")
        db.execute("create temporary table mixed (k int, n numeric, t timestamp)")
        db.execute("""insert into mixed values
                      (1, 3.5, '2024-01-01'), (1, -1.0, '2024-01-03'),
                      (1, 3.5, null), (2, null, null)""")
        sql = """select count(*), sum(n), max(t), min(t), avg(n), count(n)
                 from mixed where k = %s having count(*) >= 0"""
        row = (3, Decimal("6.0"), datetime(2024, 1, 3), datetime(2024, 1, 1), 2, 3)
        for key, expected in [(1, row), (2, (1, None, None, None, None, 0)),
                              (3, (0, None, None, None, None, 0)), (1, row)]:
            result = db.execute(sql, (key,), prepare=True).fetchone()
            assert result == expected, result
        # The aggregate numbers straddle the end of the inline native bitmap.
        counts = ", ".join(f"count(*) filter (where k <= {i})" for i in range(13))
        result = db.execute(f"select sum(n), {counts}, max(t), array_agg(k) from mixed where k = 1").fetchone()
        assert result == (Decimal("6.0"), 0, *((3,) * 12), datetime(2024, 1, 3), [1, 1, 1]), result
        ordered = db.execute("""select count(*), sum(distinct n), array_agg(n order by n)
                                from mixed where k = 1""").fetchone()
        assert ordered == (3, Decimal("2.5"), [Decimal("-1.0"), Decimal("3.5"), Decimal("3.5")]), ordered
        print("Mixed aggregate numbering passed")
    finally:
        db.execute("rollback")


if __name__ == "__main__":
    with psycopg.connect(autocommit=True) as conn:
        check(conn)
