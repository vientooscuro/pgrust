"""Check W2's bounded sort on a growing heap and reusing a generic plan."""

from uuid import uuid4
import psycopg
from psycopg.types.numeric import Int8


def check(db):
    src, dim = ("wide_" + uuid4().hex for _ in range(2))
    db.execute("begin")
    try:
        db.execute("set local statement_timeout='8s'")
        db.execute("set local plan_cache_mode=force_generic_plan")
        db.execute("set local work_mem='4MB'")
        db.execute("set local random_page_cost=1")
        for op in ("mergejoin", "hashjoin", "bitmapscan", "indexonlyscan", "memoize"):
            db.execute(f"set local enable_{op}=off")
        db.execute(f"create table {src}(k int, ord int, fk int, pad text)")
        db.execute(f"create table {dim}(k int primary key, label text)")
        db.execute(f"alter table {dim} alter column label set storage external")
        db.execute(f"""insert into {dim} select i,case when i=2 then repeat('p',12000)
            when i=3 then null else 'v'||i end from generate_series(1,2000) as g(i) where i<>4""")

        def add(lo, hi):
            db.execute(f"""insert into {src}(k,ord,fk,pad) select i,case i when 1 then null
                when 2 then '-2147483648'::int when 3 then 2147483647 else i end,
                nullif(i%6,0),repeat('z',520) from generate_series({lo},{hi}) as g(i)""")

        add(1, 82)
        db.execute(f"alter table {src} add column bonus int default 23")
        for rel in (src, dim):
            db.execute(f"analyze {rel}")

        def row(i):
            key = i % 6
            return (
                i,
                {1: None, 2: -2147483648, 3: 2147483647}.get(i, i),
                None if key in (0, 4) else key,
                {0: "?", 1: "v1", 2: "p" * 12000, 3: "?", 4: "?", 5: "v5"}[key],
                23,
            )

        def page(total, n, desc, first, multi=False):
            order = (
                "x.fk asc nulls first,x.k desc"
                if multi
                else "x.ord " + ("desc" if desc else "asc") + " nulls " + ("first" if first else "last")
            )
            stmt = f"""select x.k,x.ord,y.k,coalesce(y.label,'?'),x.bonus from {src} x
                 left join {dim} y on y.k=x.fk order by {order} limit %s"""
            got = db.execute(stmt, (Int8(n),), prepare=True, binary=desc).fetchall()
            if multi:
                ids = sorted(range(1, total + 1), key=lambda i: (i % 6, -i))
            else:
                ids = [2] + list(range(4, total + 1)) + [3]
                if desc:
                    ids.reverse()
                ids = ([1] + ids) if first else (ids + [1])
            exp = [row(i) for i in ids[:n]]
            assert got == exp, (order, [t[:3] for t in got], [t[:3] for t in exp])

        for desc in (False, True):
            for first in (False, True):
                page(82, 40, desc, first)
        page(82, 40, False, True, True)
        db.execute("set local work_mem='64kB'")
        page(82, 40, True, False)
        db.execute("set local work_mem='4MB'")
        page(82, 40, True, False)
        db.execute("savepoint growth")
        add(83, 1800)
        page(1800, 40, True, False)
        page(1800, 40, False, True, True)
        db.execute("rollback to savepoint growth")
        db.execute("release savepoint growth")
        page(82, 40, True, False)
        db.execute(f"delete from {src}")
        stmt = f"""select x.k,x.ord,y.k,coalesce(y.label,'?'),x.bonus from {src} x
                 left join {dim} y on y.k=x.fk order by x.ord desc nulls last limit %s"""
        assert not db.execute(stmt, (Int8(40),), prepare=True).fetchall()
        print(
            "work_mem, stale pages, late winners, nulls and int4 limits, second key, missing attr, toast and rollback ok"
        )
    finally:
        db.execute("rollback")


if __name__ == "__main__":
    with psycopg.connect(autocommit=True) as db:
        check(db)
