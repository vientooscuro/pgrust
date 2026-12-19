"""Check the handoff to an empty outer probe with misses and hits on the same statement."""

from uuid import uuid4
import psycopg
from psycopg.types.numeric import Int4, Int8


def check(db):
    x, y = ("driven_" + uuid4().hex for _ in range(2))
    db.execute("begin")
    try:
        db.execute("set local statement_timeout='8s'")
        for op in ("mergejoin", "hashjoin", "bitmapscan", "indexonlyscan", "seqscan", "memoize"):
            db.execute(f"set local enable_{op}=off")
        db.execute(f'create table {x}(k int primary key,tag text collate "C",fk int)')
        db.execute(f"create table {y}(k int primary key,name text)")
        db.execute(f"insert into {x} values (1,'ok',10),(2,'OK',20),(3,null,10),(4,'ok',40),(5,'ok',null)")
        db.execute(f"insert into {y} values (10,'ten'),(20,'twenty')")
        for rel in (x, y):
            db.execute("analyze " + rel)

        def page(k, expected, binary=False, n=1):
            sql = f"""select x.k as main_key,y.k as linked_key,coalesce(y.name,'?') as label
               from {x} x left join {y} y on y.k=x.fk
               where x.k=%s and x.tag='ok' limit %s"""
            cur = db.execute(sql, (None if k is None else Int4(k), Int8(n)), prepare=True, binary=binary)
            assert [(c.name, c.type_code) for c in cur.description] == [
                ("main_key", 23),
                ("linked_key", 23),
                ("label", 25),
            ]
            assert cur.fetchall() == expected

        for mode in ("force_generic_plan", "force_custom_plan"):
            db.execute("set local plan_cache_mode=" + mode)
            for binary in (False, True):
                for k in (8, None, 2, 3):
                    page(k, [], binary)
                page(1, [(1, 10, "ten")], binary)
                page(1, [], binary, 0)
                page(4, [(4, None, "?")], binary, 50)
                page(5, [(5, None, "?")], binary)
            db.execute("savepoint edited")
            db.execute(f"delete from {x} where k=1")
            db.execute(f"insert into {x} values (8,'ok',20)")
            page(1, [])
            page(8, [(8, 20, "twenty")], True)
            db.execute("rollback to savepoint edited")
            db.execute("release savepoint edited")
            page(8, [])
            page(1, [(1, 10, "ten")])
        print("same-key misses, filtered and joined hits, null keys, rebind and rollback ok")
    finally:
        db.execute("rollback")


if __name__ == "__main__":
    with psycopg.connect(autocommit=True) as db:
        check(db)
