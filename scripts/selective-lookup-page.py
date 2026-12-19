"""Selective joins followed by key lookups and a non-unique fallback."""
from uuid import uuid4

import psycopg


def check(db):
    prefix = "pfx_" + uuid4().hex
    a, b, c, d = [prefix + x for x in ("a", "b", "c", "d")]
    db.execute("begin")
    try:
        db.execute("set local statement_timeout = '12s'")
        db.execute("set local join_collapse_limit = 8")
        db.execute("set local max_parallel_workers_per_gather = 0")
        db.execute(f"create table {a}(id int primary key, grp int)")
        db.execute(f"create table {b}(id int primary key, fk int)")
        db.execute(f"create table {c}(id int primary key, ok bool)")
        db.execute(f"create table {d}(id int primary key, k int, label int)")
        db.execute(f"insert into {a} select i, i%100 from generate_series(1,1200) i")
        db.execute(f"insert into {b} select i, i%19 from generate_series(1,1200) i")
        db.execute(f"insert into {c} select i, i%3<>0 from generate_series(1,1200) i")
        db.execute(f"insert into {d} select i, i%8, i*11 from generate_series(1,22) i where i%5<>0")
        for rel in (a, b, c, d):
            db.execute("analyze " + rel)
        labels = {i: i * 11 for i in range(1, 23) if i % 5}
        # The last join always has a unique index, but only on id.
        for column in ("id", "k"):
            statement = f"""
                select a.id,u.label,v.label,w.label,x.label,y.label
                from {a} a join {b} b on a.id=b.id join {c} c on c.id=b.id
                left join {d} u on u.id=b.fk
                left join {d} v on v.id=u.id+1
                left join {d} w on w.id=b.fk+2
                left join {d} x on x.id=b.fk+3
                left join {d} y on y.{column}=b.fk
                where a.grp=2 and c.ok order by a.id,y.label limit 50
            """
            expected = []
            for i in range(2, 1201, 100):
                if i % 3 == 0:
                    continue
                k = i % 19
                v = labels.get(k + 1) if k in labels else None
                matches = [z for ident, z in labels.items() if (ident if column == "id" else ident % 8) == k]
                for y in matches or [None]:
                    expected.append((i, labels.get(k), v, labels.get(k + 2), labels.get(k + 3), y))
            assert db.execute(statement).fetchall() == expected
    finally:
        db.execute("rollback")


if __name__ == "__main__":
    with psycopg.connect(autocommit=True) as db:
        check(db)
    print("selective driver, left lookups, non-unique join and null extension ok")
