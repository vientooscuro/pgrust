"""Reverse hash pages preserve duplicate build keys and require a unique probe key."""

import psycopg
from psycopg.types.numeric import Int8
from uuid import uuid4


def check(db):
    src, dim, other, pk = ("rev_" + uuid4().hex for _ in range(4))
    db.execute("begin")
    try:
        db.execute("set local statement_timeout='8s'")
        db.execute("set local work_mem='4MB'")
        db.execute("set local join_collapse_limit=1")
        db.execute("set local plan_cache_mode=force_generic_plan")
        db.execute("set local enable_hashjoin=on")
        for method in ("indexonlyscan", "indexscan", "mergejoin", "nestloop", "bitmapscan"):
            db.execute(f"set local enable_{method}=off")
        db.execute(f"create table {src}(k int primary key,fk int,ord int)")
        db.execute(f"create table {dim}(label text,k int constraint {pk} primary key,link int)")
        db.execute(f"create table {other}(k int primary key,label text)")
        db.execute(f"""insert into {src} select i,nullif(i%9,0),nullif(i,7)
            from generate_series(1,39) g(i)""")
        db.execute(f"""insert into {dim} select case when i<>3 then 'v'||i end,i,nullif(i%6,0)
            from generate_series(1,300) g(i) where i<>5""")
        db.execute(f"""insert into {other} values (1,'one'),(2,null),(3,'three'),(5,'five')""")
        for t in (src, dim, other):
            db.execute(f"analyze {t}")

        def page(n=50, rev=False, duplicates=False, updated=False):
            order = "desc nulls first" if rev else "asc nulls last"
            stmt = f"""select x.k,x.ord,y.k,coalesce(y.label,'?'),z.k,coalesce(z.label,'!')
                from {src} x left join {dim} y on y.k=x.fk
                left join {other} z on z.k=y.link order by x.ord {order} limit %s"""
            got = db.execute(stmt, (Int8(n),), prepare=True, binary=rev).fetchall()
            ids = [k for k in range(1, 40) if k != 7] + [7]
            exp = []
            labels = {1: "one", 2: None, 3: "three", 5: "five"}
            for k in ids[::-1] if rev else ids:
                d = k % 9 if k % 9 not in (0, 5) else None
                z = d % 6 if d else None
                s = ("v" + str(d)) if d not in (None, 3) else "?"
                if updated and d == 1:
                    z, s = 5, "changed"
                o = None if k == 7 else k
                exp.append((k, o, d, s, z if z in labels else None, labels.get(z) or "!"))
                if duplicates and d == 1:
                    exp.append((k, o, d, "duplicate", 3, "three"))
            if duplicates:
                assert len(exp) <= n
                assert [t[0] for t in got] == [t[0] for t in exp]
                got.sort(key=lambda r: (r[0], r[3]))
                exp.sort(key=lambda r: (r[0], r[3]))
            assert got == exp[:n], (n, rev, got[:6], exp[:6])

        page()
        page(15, True)
        page(1)
        db.execute("savepoint change")
        db.execute(f"update {dim} set label='changed',link=5 where k=1")
        page(updated=True)
        db.execute("rollback to savepoint change")
        db.execute("release savepoint change")
        page()
        db.execute("savepoint nonunique")
        db.execute(f"alter table {dim} drop constraint {pk}")
        db.execute(f"insert into {dim} values ('duplicate',1,3)")
        page(64, duplicates=True)
        db.execute("rollback to savepoint nonunique")
        db.execute("release savepoint nonunique")
        page()
        db.execute("set local work_mem='64kB'")
        page()
        db.execute("set local work_mem='4MB'")
        db.execute(f"insert into {dim} select repeat('x',120),i,1 from generate_series(301,4000) g(i)")
        page()
        db.execute(f"delete from {src}")
        assert (
            db.execute(
                f"""select x.k,x.ord,y.k,z.k from {src} x left join {dim} y on y.k=x.fk
            left join {other} z on z.k=y.link order by x.ord limit %s""",
                (Int8(10),),
                prepare=True,
            ).fetchall()
            == []
        )
        print(
            "preserved duplicates, downstream nulls, sort bounds, changed PK, work_mem, growth and empty driver ok"
        )
    finally:
        db.execute("rollback")


if __name__ == "__main__":
    with psycopg.connect(autocommit=True) as db:
        check(db)
