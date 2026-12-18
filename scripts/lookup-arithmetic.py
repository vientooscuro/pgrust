"""Check strict arithmetic, conversions and time zone changes on lookup pages."""

from datetime import datetime, timedelta, timezone
from decimal import Decimal
from uuid import uuid4

import psycopg
from psycopg.types.numeric import Int8


def check(db):
    src, dim = ("calc_" + uuid4().hex for _ in range(2))
    db.execute("begin")
    try:
        db.execute("set local statement_timeout = '10s'")
        for setting in (
            "enable_hashjoin",
            "enable_mergejoin",
            "enable_seqscan",
            "enable_bitmapscan",
            "enable_indexonlyscan",
        ):
            db.execute(f"set local {setting} = off")
        db.execute(f"create table {src}(id int primary key, fk int, v int)")
        db.execute(
            f"create table {dim}(id int primary key, f float8, x numeric, t timestamptz, d interval, day date)"
        )
        db.execute(f"insert into {src} values (1,1,3),(2,null,2147483647),(3,3,-7),(4,2,11),(5,1,2147483647)")
        db.execute(f"""insert into {dim} values
                        (1,1.75,1.6,'2024-03-09 12:20:00-05','1 day','2024-03-10'),
                        (2,-3.75,-1.5,'2024-11-02 11:00:00-04','2 days','2024-11-04')""")
        db.execute(f"insert into {dim} (id) select i from generate_series(4,950) i")
        db.execute(f"analyze {src}")
        db.execute(f"analyze {dim}")
        tables = f"from {src} s left join {dim} d on d.id=s.fk order by s.id limit %s"
        query = f"""select s.id, d.f::numeric, d.f::int, d.t+d.d as later,
                       d.t>=d.day::timestamptz, d.d<interval '48 hours', d.x*d.x, d.f+d.f,
                       case when s.id<>5 then s.v*d.id else 0 end {tables}"""
        for mode in ("force_custom_plan", "force_generic_plan"):
            db.execute("set local plan_cache_mode = " + mode)
            for zone in ("UTC", "America/New_York", "UTC"):
                db.execute("set local timezone = '" + zone + "'")
                # Adding a calendar day across the New York spring transition takes 23 hours.
                start = datetime(2024, 3, 9, 17, 20, tzinfo=timezone.utc)
                later = start + timedelta(hours=23 if zone != "UTC" else 24)
                for n in (5, 1, 3):
                    got = db.execute(query, (Int8(n),), prepare=True, binary=n == 5).fetchall()
                    assert len(got) == n
                    assert got[0][:3] == (1, 1.75, 2)
                    assert got[0][3] == later, got[0][3]
                    assert got[0][4:6] == (False, True)
                    assert got[0][6] == Decimal("2.56") and got[0][7:] == (3.5, 3)
                    for row in got[1:3]:
                        assert all(x is None for x in row[1:])
                    if n == 5:
                        assert got[3][1:3] == (-3.75, -4)
                        assert got[3][4:] == (False, False, 2.25, -7.5, 22)
                        assert got[4][-1] == 0
        db.execute("savepoint overflow")
        try:
            db.execute(f"select s.id, s.v * 2 * d.id {tables}", (Int8(5),), prepare=True)
        except psycopg.errors.NumericValueOutOfRange:
            db.execute("rollback to savepoint overflow")
        else:
            raise AssertionError("integer overflow was not reported")
    finally:
        db.execute("rollback")


if __name__ == "__main__":
    with psycopg.connect(autocommit=True) as db:
        check(db)
    print("Lookup arithmetic checks passed")
