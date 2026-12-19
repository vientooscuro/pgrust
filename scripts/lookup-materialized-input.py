"""A materialized dimension must preserve visible values and single-row semantics."""

from uuid import uuid4

import psycopg
from psycopg.types.numeric import Int8


def check(db):
    src, dim = ("mkey_" + uuid4().hex for _ in range(2))
    db.execute("begin")
    try:
        db.execute("set local statement_timeout='8s'")
        for op in ("mergejoin", "hashjoin", "indexonlyscan", "bitmapscan", "memoize"):
            db.execute(f"set local enable_{op}=off")
        db.execute("set local enable_material=on")
        db.execute("set local random_page_cost=8")
        db.execute(f"create table {src}(k int primary key, fk int)")
        db.execute(f"create table {dim}(label text, k int primary key, quantity int)")
        db.execute(f"insert into {src} select i, nullif(i%6,0) from generate_series(1,2500) as g(i)")
        db.execute(f"insert into {dim} values ('A',1,10),(null,2,20),('C',3,null),('D',4,40)")
        for rel in (src, dim):
            db.execute(f"analyze {rel}")
        ref = {1: ("A", 10), 2: (None, 20), 3: ("C", None), 4: ("D", 40)}

        def page(n, inner=False, desc=False, binary=False):
            stmt = f"""select x.k as row_key, y.quantity as amount, y.k as found_key, y.label as name
                from {src} x {"inner" if inner else "left"} join {dim} y on y.k=x.fk
                order by x.k {"desc" if desc else "asc"} limit %s"""
            cur = db.execute(stmt, (Int8(n),), prepare=True, binary=binary)
            assert [(c.name, c.type_code) for c in cur.description] == [
                ("row_key", 23),
                ("amount", 23),
                ("found_key", 23),
                ("name", 25),
            ]
            exp = []
            for i in range(2500, 0, -1) if desc else range(1, 2501):
                if len(exp) >= n:
                    break
                key = i % 6
                if key in ref:
                    label, amount = ref[key]
                    exp.append((i, amount, key, label))
                elif not inner:
                    exp.append((i, None, None, None))
            assert cur.fetchall() == exp

        for mode in ("force_custom_plan", "force_generic_plan"):
            db.execute("set local plan_cache_mode=" + mode)
            for n in (0, 1, 50, 64, 65):
                page(n)
                page(n, inner=True, desc=True, binary=True)
            db.execute("savepoint changed")
            db.execute(f"update {dim} set label='new', quantity=0 where k=1")
            db.execute(f"delete from {dim} where k=4")
            saved = ref.copy()
            ref[1] = ("new", 0)
            del ref[4]
            page(50, binary=True)
            db.execute("rollback to savepoint changed")
            db.execute("release savepoint changed")
            ref = saved
            page(50)
        db.execute(f"insert into {dim} select 'v',i,i+100 from generate_series(8,2400) as g(i)")
        page(50)
        db.execute(f"alter table {dim} drop constraint {dim}_pkey")
        db.execute(f"insert into {dim} values ('duplicate',1,-10)")
        many = f"""select x.k,y.quantity from {src} x left join {dim} y on x.fk=y.k
            order by x.k,y.quantity limit %s"""
        assert db.execute(many, (Int8(4),)).fetchall() == [(1, -10), (1, 10), (2, 20), (3, None)]
        print("materialized lookup, nulls, row order, rollback, growth and duplicate fallback ok")
    finally:
        db.execute("rollback")


if __name__ == "__main__":
    with psycopg.connect(autocommit=True) as db:
        check(db)
