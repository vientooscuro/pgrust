"""Fixed and index-only inner joins with a changing driver, snapshot and parameters."""

import psycopg
from psycopg.types.numeric import Int4, Int8
from uuid import uuid4


def check(db):
    a, b = ("only_" + uuid4().hex for _ in range(2))
    db.execute("begin")
    try:
        db.execute("set local statement_timeout='8s'")
        for op in ("mergejoin", "hashjoin", "bitmapscan"):
            db.execute(f"set local enable_{op}=off")
        db.execute("set local random_page_cost=1")
        db.execute(f"create table {a}(k int primary key, fk int)")
        db.execute(f"create table {b}(v text, k int primary key)")
        db.execute(f"insert into {a} select i, nullif(i%7,0) from generate_series(1,800) as g(i)")
        db.execute(f"insert into {b} select 'v'||i,i from generate_series(1,2500) as g(i) where i<>6")
        db.execute(f"analyze {a}")
        db.execute(f"analyze {b}")

        def fixed(key, label, inner=False, limit=50):
            stmt = f"""select x.k, y.k as found_key, y.v as label
                from {a} x {"inner" if inner else "left"} join {b} y on y.k=%s
                order by x.k limit %s"""
            cur = db.execute(
                stmt, (Int4(key) if key is not None else None, Int8(limit)), prepare=True, binary=inner
            )
            exp = (
                []
                if inner and label is None
                else [(i, None if label is None else key, label) for i in range(1, limit + 1)]
            )
            assert cur.fetchall() == exp

        def only(inner=False, removed=6, limit=50):
            stmt = f"""select x.k, y.k as found_key
                from {a} x {"inner" if inner else "left"} join {b} y on y.k=x.fk
                order by x.k desc limit %s"""
            rows = db.execute(stmt, (Int8(limit),), prepare=True, binary=True).fetchall()
            exp = []
            for i in range(800, 0, -1):
                key = i % 7
                if key and key not in (6, removed):
                    exp.append((i, key))
                elif not inner:
                    exp.append((i, None))
                if len(exp) >= limit:
                    break
            assert rows == exp

        for mode in ("force_generic_plan", "force_custom_plan"):
            db.execute("set local plan_cache_mode=" + mode)
            for material in ("on", "off"):
                db.execute("set local enable_material=" + material)
                for key, label in ((1, "v1"), (6, None), (3, "v3"), (None, None)):
                    fixed(key, label)
                    fixed(key, label, inner=True)
            for memoize in ("on", "off"):
                db.execute("set local enable_memoize=" + memoize)
                only()
                only(inner=True)
            db.execute("savepoint changed")
            db.execute(f"delete from {b} where k=1")
            db.execute(f"update {b} set v='new' where k=3")
            fixed(1, None)
            fixed(3, "new")
            only(removed=1)
            db.execute("rollback to savepoint changed")
            db.execute("release savepoint changed")
            fixed(1, "v1")
            only()
        db.execute(f"alter table {b} drop constraint {b}_pkey")
        db.execute(f"insert into {b} values ('duplicate',1)")
        multi = f"""select x.k,y.v from {a} x left join {b} y on y.k=%s
            order by x.k,y.v limit %s"""
        assert db.execute(multi, (Int4(1), Int8(4))).fetchall() == [
            (1, "duplicate"),
            (1, "v1"),
            (2, "duplicate"),
            (2, "v1"),
        ]
        print(
            "fixed and index-only lookup, fresh key on rebind, visibility, nulls, missing rows and duplicate fallback ok"
        )
    finally:
        db.execute("rollback")


if __name__ == "__main__":
    with psycopg.connect(autocommit=True) as db:
        check(db)
