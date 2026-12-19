"""Multi-dimension pages must keep driver order, null extension and input dependencies."""

import psycopg
from psycopg.types.numeric import Int8
from uuid import uuid4


def check(db):
    src, a, b = ("hchain_" + uuid4().hex for _ in range(3))
    db.execute("begin")
    try:
        db.execute("set local statement_timeout='8s'")
        for op in ("mergejoin", "nestloop", "bitmapscan", "indexscan", "indexonlyscan"):
            db.execute(f"set local enable_{op}=off")
        db.execute("set local enable_hashjoin=on")
        db.execute("set local join_collapse_limit=1")
        db.execute(f"create table {src}(k int primary key, ord int, fk int)")
        db.execute(f"create table {a}(label text, ref int, k int primary key)")
        db.execute(f"create table {b}(label text, k int primary key)")
        db.execute(f"insert into {src} select i,nullif(i,7),nullif(i%8,0) from generate_series(1,72) as g(i)")
        db.execute(
            f"insert into {a} values ('red',1,1),('blue',2,2),('green',3,3),(null,2,4),('gray',null,5),('navy',4,6)"
        )
        db.execute(f"insert into {b} values ('one',1),(null,2),('four',4)")
        for t in (src, a, b):
            db.execute(f"analyze {t}")
        first = {
            1: ("red", 1),
            2: ("blue", 2),
            3: ("green", 3),
            4: (None, 2),
            5: ("gray", None),
            6: ("navy", 4),
        }
        second = {1: "one", 2: None, 4: "four"}

        def page(n=50, rev=False):
            sql = f"""select x.k,x.ord,coalesce(y.label,'?') as lhs,z.k is null as missing,
                coalesce(z.label,'!') as rhs from {src} x left join {a} y on x.fk=y.k
                left join {b} z on y.ref=z.k order by x.ord {"desc nulls last" if rev else "asc nulls first"} limit %s"""
            got = db.execute(sql, (Int8(n),), prepare=True, binary=rev).fetchall()
            ids = [7] + [i for i in range(1, 73) if i != 7]
            exp = []
            for i in (ids[::-1] if rev else ids)[:n]:
                label, key = first.get(i % 8, (None, None))
                exp.append(
                    (i, None if i == 7 else i, label or "?", key not in second, second.get(key) or "!")
                )
            assert got == exp

        for mode in ("force_generic_plan", "force_custom_plan"):
            db.execute("set local plan_cache_mode=" + mode)
            for n in (1, 50, 64, 65):
                page(n)
                page(n, True)
            db.execute("savepoint edit")
            db.execute(f"update {a} set ref=4 where k=1")
            db.execute(f"delete from {b} where k=2")
            first[1] = ("red", 4)
            del second[2]
            page()
            db.execute("rollback to savepoint edit")
            db.execute("release savepoint edit")
            first[1] = ("red", 1)
            second[2] = None
            page()
        db.execute(f"insert into {b} select 'unused',i from generate_series(101,2100) as g(i)")
        page()
        print("sorted joined pages, chained lookups, missing and null keys, growth and rollback ok")
    finally:
        db.execute("rollback")


if __name__ == "__main__":
    with psycopg.connect(autocommit=True) as db:
        check(db)
