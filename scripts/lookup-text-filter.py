"""Residual index predicates must run before LIMIT and before null extension."""

from uuid import uuid4
import psycopg
from psycopg.types.numeric import Int4, Int8


def check(db):
    x, y, tiny = ("flags_" + uuid4().hex for _ in range(3))
    db.execute("begin")
    try:
        db.execute("set local statement_timeout='8s'")
        for op in ("mergejoin", "hashjoin", "bitmapscan", "indexonlyscan"):
            db.execute(f"set local enable_{op}=off")
        db.execute("set local enable_seqscan=off")
        db.execute("set local random_page_cost=1")
        db.execute(f'create table {x}(k int primary key, fk int, category text collate "C")')
        db.execute(f'create table {y}(category text collate "C", k int primary key, label text)')
        db.execute(f"create table {tiny}(k int primary key, label text)")
        db.execute(f"""insert into {x} select i,nullif(i%9,0),
            case when i%4=0 then null when i%4=1 then 'ok' else 'OK' end from generate_series(1,240) as g(i)""")
        db.execute(f"""insert into {y} select case when i=5 then repeat('x',40000) when i%3=0 then null
            when i%3=1 then 'ok' else 'OK' end,i,'v'||i from generate_series(1,2500) as g(i) where i<>8""")
        db.execute(f"insert into {tiny} values (1,'one'),(2,'two'),(4,null)")
        for rel in (x, y, tiny):
            db.execute(f"analyze {rel}")

        def page(residual, inner, n=50, ok=(1, 4, 7)):
            join = "inner" if inner else "left"
            pred = " and y.category='ok'" if residual else ""
            where = "" if residual else " where x.category='ok'"
            sql = f"""select x.k,y.k,y.label from {x} x {join} join {y} y on y.k=x.fk{pred}
                {where} order by x.k limit %s"""
            got = db.execute(sql, (Int8(n),), prepare=True, binary=inner).fetchall()
            exp = []
            for i in range(1, 241):
                if len(exp) == n:
                    break
                if not residual and i % 4 != 1:
                    continue
                k = i % 9
                if 1 <= k <= 7 and (not residual or k in ok):
                    exp.append((i, k, "v" + str(k)))
                elif not inner:
                    exp.append((i, None, None))
            assert got == exp, (residual, inner, n, got[:4], exp[:4])

        for mode in ("force_custom_plan", "force_generic_plan"):
            db.execute("set local plan_cache_mode=" + mode)
            for memo in ("on", "off"):
                db.execute("set local enable_memoize=" + memo)
                for driver in (False, True):
                    for inner in (False, True):
                        page(not driver, inner)
            db.execute("savepoint changed")
            db.execute(f"update {y} set category='ok' where k=2")
            page(True, False, ok=(1, 2, 4, 7))
            db.execute("rollback to savepoint changed")
            db.execute("release savepoint changed")
            page(True, True)
        db.execute("set local enable_seqscan=on")
        db.execute("set local enable_indexscan=off")
        for mode in ("force_custom_plan", "force_generic_plan"):
            db.execute("set local plan_cache_mode=" + mode)
            for key in (1, 2, 3, 4, None):
                sql = f"""select x.k,t.k,t.label from {x} x left join {tiny} t on t.k=%s
                    where x.k=%s limit %s"""
                rows = db.execute(
                    sql, (Int4(key) if key is not None else None, Int4(8), Int8(1)), prepare=True
                ).fetchall()
                exp = [(8, key if key in (1, 2, 4) else None, {1: "one", 2: "two"}.get(key))]
                assert rows == exp
        print(
            "text scan predicates, distinct case, toast, null extension, filter before limit and bound heap keys ok"
        )
    finally:
        db.execute("rollback")


if __name__ == "__main__":
    with psycopg.connect(autocommit=True) as db:
        check(db)
