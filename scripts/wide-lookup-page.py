"""Run a wide page with and without null-extended lookups across promotion."""
from uuid import uuid4

import psycopg


def check(db):
    name = "mixed_" + uuid4().hex
    dim = name + "_d"
    tag = name + "_t"
    db.execute("begin")
    try:
        db.execute("set local statement_timeout = '12s'")
        db.execute("set local enable_hashjoin = off")
        db.execute("set local enable_mergejoin = off")
        db.execute("set local max_parallel_workers_per_gather = 0")
        db.execute(f"create table {name}(k int, fk int)")
        db.execute(f"create table {dim}(id int primary key, enabled bool)")
        db.execute(f"create table {tag}(id int primary key, label text)")
        db.execute(f"insert into {name} select i,i%1024 from generate_series(4800,1,-1) i")
        db.execute(f"insert into {dim} select i,i%2=0 from generate_series(1,1024) i where i%4<>0")
        db.execute(f"insert into {tag} select i,'ok' from generate_series(1,1024) i where i%3=0")
        for t in (name, dim, tag):
            db.execute(f"analyze {t}")

        flags = [f"case when d.enabled then {i} else -{i} end" for i in range(1, 241)]
        query = (
            "select s.k, t.label, " + ", ".join(flags) +
            f" from {name} s left join {dim} d on d.id = s.fk left join {tag} t on t.id = d.id "
            "order by s.k limit 48 offset 8"
        )

        def expect(changed=False):
            for k in range(9, 57):
                sign = 1 if k % 4 == 2 else -1
                label = "ok" if k % 4 and k % 3 == 0 else None
                if changed and k == 10:
                    sign = -1
                yield k, label, *(i * sign for i in range(1, 241))

        assert db.execute(query, binary=True, prepare=True).fetchall() == list(expect())
        db.execute("savepoint edit")
        db.execute(f"update {dim} set enabled=false where id=10")
        assert db.execute(query, prepare=True).fetchall() == list(expect(True))
        db.execute("rollback to savepoint edit")
        assert db.execute(query, binary=True, prepare=True).fetchall() == list(expect())
    finally:
        db.execute("rollback")


if __name__ == "__main__":
    with psycopg.connect(autocommit=True) as conn:
        check(conn)
    print("wide page values and nulls ok")
