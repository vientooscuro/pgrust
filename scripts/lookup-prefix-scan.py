"""A nonunique btree is safe only when it drives the page. Test every duplicate and direction."""

from uuid import uuid4
import psycopg
from psycopg.types.numeric import Int4, Int8


def check(db):
    src, dim, tiny, wide = ("walker_" + uuid4().hex for _ in range(4))
    db.execute("begin")
    try:
        db.execute("set local statement_timeout='10s'")
        for op in ("mergejoin", "hashjoin", "bitmapscan", "indexonlyscan"):
            db.execute(f"set local enable_{op}=off")
        db.execute("set local enable_seqscan=off")
        db.execute("set local random_page_cost=1")
        db.execute(f"create table {src}(k int, grp int, fk int, pad text)")
        db.execute(f"create index on {src}(grp,k)")
        db.execute(f"create table {dim}(k int primary key,label text)")
        db.execute(f"create table {tiny}(k int primary key, fk int)")
        db.execute(f"create table {wide}(k int primary key, fk int, pad text)")
        db.execute(
            f"insert into {src} select i,i%90,nullif(i%7,0),repeat('x',140) from generate_series(1,9000) as g(i)"
        )
        db.execute(f"insert into {dim} select i,'v'||i from generate_series(1,2200) as g(i) where i<>4")
        db.execute(f"insert into {tiny} select i,i%7 from generate_series(1,500) as g(i)")
        db.execute(f"insert into {wide} select i,i%7,repeat('z',550) from generate_series(1,75) as g(i)")
        for rel in (src, dim, tiny, wide):
            db.execute(f"analyze {rel}")

        def label(i):
            return "?" if i % 7 in (0, 4) else "v" + str(i % 7)

        def page(g, n, desc=False, empty=False):
            sql = f"""select x.k,coalesce(y.label,'?') as label from {src} x left join {dim} y on y.k=x.fk
                where x.grp=%s order by x.k {"desc" if desc else "asc"} limit %s"""
            got = db.execute(
                sql, (None if g is None else Int4(g), Int8(n)), prepare=True, binary=desc
            ).fetchall()
            seq = range(9000, 0, -1) if desc else range(1, 9001)
            exp = [] if empty else [(i, label(i)) for i in seq if i % 90 == g][:n]
            assert got == exp, (g, n, desc, got[:4], exp[:4])

        for mode in ("force_generic_plan", "force_custom_plan"):
            db.execute("set local plan_cache_mode=" + mode)
            for n in (1, 50, 64, 65):
                for g in (2, 89, None, -1):
                    page(g, n)
                    page(g, n, True)
            db.execute("savepoint removed")
            db.execute(f"delete from {src} where grp=2")
            page(2, 50, empty=True)
            db.execute("rollback to savepoint removed")
            db.execute("release savepoint removed")
            page(2, 50)
        db.execute("set local enable_seqscan=on")
        db.execute("set local enable_indexscan=off")
        sql = f"""select x.k,coalesce(y.label,'?') from {src} x left join {dim} y on y.k=x.fk limit %s"""
        seen = db.execute(sql, (Int8(50),), prepare=True).fetchall()
        assert len(seen) == 50 and len(set(seen)) == 50 and all(name == label(k) for k, name in seen)
        stmt = f"""select x.k,coalesce(y.label,'?') from {tiny} x left join {dim} y on y.k=x.fk where x.k=%s limit %s"""
        for k in (16, 475, 501):
            found = db.execute(stmt, (Int4(k), Int8(1)), prepare=True).fetchall()
            assert found == ([(k, label(k))] if k <= 500 else [])
        order = f"""select x.k,coalesce(y.label,'?') from {wide} x left join {dim} y on y.k=x.fk order by x.k desc limit %s"""
        got = db.execute(order, (Int8(50),), prepare=True).fetchall()
        assert got == [(k, label(k)) for k in range(75, 25, -1)]
        db.execute(f"delete from {tiny}")
        assert db.execute(stmt, (Int4(16), Int8(1)), prepare=True).fetchall() == []
        db.execute(f"insert into {tiny} values (16,1)")
        assert db.execute(stmt, (Int4(16), Int8(1)), prepare=True).fetchall() == [(16, "v1")]
        print(
            "ordered duplicate prefix scans, reverse and null keys, physical budgets, empty and repopulated heaps ok"
        )
    finally:
        db.execute("rollback")


if __name__ == "__main__":
    with psycopg.connect(autocommit=True) as db:
        check(db)
