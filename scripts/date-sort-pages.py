"""Exact late limit over a sorted feed with two nonunique left probes, no external data."""

from uuid import uuid4
import psycopg
from psycopg.types.numeric import Int8


def check(db):
    x, a, b = ("feed_" + uuid4().hex for _ in range(3))
    db.execute("begin")
    try:
        db.execute("set local statement_timeout='10s'")
        db.execute("set local plan_cache_mode=force_generic_plan")
        db.execute("set local random_page_cost=1")
        db.execute("set local join_collapse_limit=1")
        for op in ("hashjoin", "mergejoin", "memoize", "bitmapscan", "indexonlyscan"):
            db.execute(f"set local enable_{op}=off")
        db.execute(f"create table {x}(k int, ord timestamp)")
        db.execute(f"create table {a}(k int, link int)")
        db.execute(f"create table {b}(k int, ok boolean)")
        db.execute(f"create index on {a}(k)")
        db.execute(f"create index on {b}(k)")
        db.execute(f"""insert into {x} select (i*47)%58789,timestamp '2025-01-01'-((i*47)%58789)*interval '1 second'
            from generate_series(1,58788) as g(i)""")
        db.execute(f"insert into {a} select i,i from generate_series(1,2400) as g(i)")
        db.execute(f"insert into {a} select i,-i from generate_series(13,1105,13) as g(i)")
        db.execute(f"insert into {b} select i,true from generate_series(22,1078,22) as g(i)")
        db.execute(f"insert into {b} values (1127,true)")
        db.execute(f"insert into {b} select i,false from generate_series(3000,7000) as g(i)")
        for rel in (x, a, b):
            db.execute(f"analyze {rel}")
        stmt = f"""select x.k,coalesce(y.link,0),z.k,z.ok from {x} x
            left join {a} y on y.k=x.k
            left join {b} z on z.k=y.link
            where z.ok or (z.ok is null and x.k<0)
            order by x.ord desc limit %s"""
        expect = [(i, i, i, True) for i in [*range(22, 1079, 22), 1127]]
        for size in ("8MB", "256kB"):
            db.execute(f"set local work_mem='{size}'")
            rows = db.execute(stmt, (Int8(50),), prepare=True, binary=size == "8MB").fetchall()
            assert rows == expect, (size, len(rows), rows[-2:])
        print("sorted 58,788-row feed, duplicate probes, late 50th match, two work_mem budgets ok")
    finally:
        db.execute("rollback")


if __name__ == "__main__":
    with psycopg.connect(autocommit=True) as db:
        check(db)
