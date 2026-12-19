"""Check selective scans feeding joins and a wide projection across tier changes."""
from uuid import uuid4

import psycopg


def check(db):
    fact = "selective_" + uuid4().hex
    dim = fact + "_d"
    db.execute("begin")
    try:
        db.execute("set local statement_timeout = '12s'")
        db.execute("set local max_parallel_workers_per_gather = 0")
        db.execute(f"create table {fact}(id int, fk int, active bool)")
        db.execute(f"create table {dim}(k int, value int)")
        db.execute(f"insert into {fact} select i, i%7, i<=4 from generate_series(8192,1,-1) i")
        db.execute(f"insert into {dim} values (1, 2), (1, 3), (3, null), (6, 4)")
        for table in (fact, dim):
            db.execute(f"analyze {table}")

        cols = [f"case when d.value is null then -{i} else d.value + {i} end" for i in range(1, 121)]
        query = (
            f"with stats as materialized (select k, count(*) as n from {dim} group by k) "
            "select f.id, d.value, t.n, " + ", ".join(cols) +
            f" from (select id, fk from {fact} where active order by id offset 0) f"
            " left join stats t on t.k=f.fk"
            f" left join {dim} d on d.k=f.fk order by f.id, d.value limit 50"
        )

        def expected(count):
            result = []
            for k in range(1, count + 1):
                values = {1: [2, 3], 3: [None], 6: [4]}.get(k % 7, [])
                for v in values or [None]:
                    row = (k, v, len(values) or None, *(i + v if v is not None else -i for i in range(1, 121)))
                    result.append(row)
                    if len(result) == 50:
                        return result
            return result

        assert db.execute(query, binary=True, prepare=True).fetchall() == expected(4)
        db.execute("savepoint more")
        db.execute(f"update {fact} set active = true where id <= 128")
        assert db.execute(query, prepare=True).fetchall() == expected(128)
        db.execute("rollback to savepoint more")
        assert db.execute(query, binary=True, prepare=True).fetchall() == expected(4)
    finally:
        db.execute("rollback")


if __name__ == "__main__":
    with psycopg.connect(autocommit=True) as conn:
        check(conn)
    print("filtered page values, duplicates, nulls and growth ok")
