"""Read-only checks for unbounded Execute and cursor boundaries using libpq settings."""
from decimal import Decimal

import psycopg


ROWS = """
    select i::smallint as seq, i % 2 = 0 as even,
           case when i % 3 = 0 then null else 'abc_' || i::text end as label,
           (i::numeric / 10)::numeric(10, 2) as amount
    from generate_series(1, 2053) as g(i)
    order by i
"""


def check(db):
    db.execute("set default_transaction_read_only = on")
    db.execute("set plan_cache_mode = force_generic_plan")
    expected = [(i, i % 2 == 0, f"abc_{i}" if i % 3 else None, Decimal(i) / 10)
                for i in range(1, 2054)]
    with db.cursor() as cur:
        for binary in (False, True, False):
            cur.execute(ROWS, prepare=True, binary=binary)
            assert cur.rowcount == len(expected)
            assert cur.fetchall() == expected
        cur.execute("select 1 where false", prepare=True)
        assert cur.fetchall() == []

    with db.transaction(), db.cursor(name="paged") as cur:
        cur.execute(ROWS)
        assert cur.fetchmany(5) == expected[:5]
        assert cur.fetchmany(2) == expected[5:7]
        assert cur.fetchall() == expected[7:]
        assert cur.fetchall() == []

    # Single-row mode lets the client observe the prefix before a late
    # execution error instead of discarding it with the failed result.
    with db.cursor() as cur:
        seen = []
        try:
            for row in cur.stream("select i, 100 / (i - 257) from generate_series(1, 300) as g(i)"):
                seen.append(row[0])
        except psycopg.errors.DivisionByZero:
            assert seen == list(range(1, 257))
        else:
            raise AssertionError("expected division by zero")
        cur.execute(ROWS, prepare=True)
        assert cur.fetchall() == expected


if __name__ == "__main__":
    with psycopg.connect(autocommit=True) as conn:
        check(conn)
    print("portal batch checks passed")
