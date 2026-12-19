"""A page may cut a tied group, but every visible key and joined row must match."""
from uuid import uuid4

import psycopg


def check(db):
    name = "lookup_page_" + uuid4().hex
    keys = name + "_names"
    db.execute("begin")
    try:
        db.execute("set local statement_timeout = '12s'")
        db.execute("set local enable_hashjoin = off")
        db.execute("set local enable_mergejoin = off")
        db.execute("set local work_mem = '16MB'")
        db.execute(f'create table {name}(id int primary key, k int, label text collate "C", pad text)')
        db.execute(f"create table {keys}(id int primary key, v int)")
        db.execute(f"""
            insert into {name}
            select i, i % 1619, case when i % 101 <> 0 then (i % 157)::text end, repeat('x',160)
            from generate_series(1,36000) i
        """)
        db.execute(f"insert into {keys} select i, i*7 from generate_series(1,1618) i where i%4<>0")
        db.execute(f"analyze {name}")
        db.execute(f"analyze {keys}")
        items = {i: (None if i%101 == 0 else str(i%157), 7*(i%1619) if (i%1619)%4 else None) for i in range(1,36001)}
        stmt = f"select s.id,s.label,d.v from {name} s left join {keys} d on d.id=s.k"
        for order, desc, offset, count in [
            ("s.label nulls first", False, 330, 94),
            ("s.label desc nulls last", True, 108, 251),
            ("s.label nulls first, s.id", False, 317, 107),
        ]:
            rows = db.execute(f"{stmt} order by {order} limit {count} offset {offset}", binary=True).fetchall()
            ids = sorted(items, key=lambda i: (items[i][0] is not None, items[i][0] or ""), reverse=desc)
            page = ids[offset:offset + count]
            assert len(rows) == len({i for i, _, _ in rows}) == count
            assert [label for _, label, _ in rows] == [items[i][0] for i in page]
            assert all(items[i] == (label, value) for i, label, value in rows)
            if order.endswith("s.id"):
                assert [row[0] for row in rows] == page
        rows = db.execute(f"{stmt} order by s.label nulls first fetch first 31 rows with ties").fetchall()
        assert sorted(i for i, _, _ in rows) == [i for i in items if items[i][0] is None]
    finally:
        db.execute("rollback")


if __name__ == "__main__":
    with psycopg.connect(autocommit=True) as conn:
        check(conn)
    print("lookup page boundaries ok")
