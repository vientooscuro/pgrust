"""Bounded left hash lookups, including NULLs, spills to other plans and rescan."""

from uuid import uuid4

import psycopg
from psycopg.types.numeric import Int8


def check(db, wide):
    prefix = "sorted_hash_" + uuid4().hex
    l, r = (prefix + t for t in ("_l", "_r"))
    db.execute("begin")
    try:
        db.execute("set local statement_timeout = '10s'")
        db.execute("set local enable_nestloop = off")
        db.execute("set local enable_mergejoin = off")
        db.execute("set local enable_bitmapscan = off")
        db.execute("set local enable_indexscan = off")
        db.execute("set local enable_indexonlyscan = off")
        db.execute("set local max_parallel_workers_per_gather = 0")
        db.execute(f"create table {l}(label text, k int, fk int, payload text)")
        db.execute(f"alter table {l} alter column payload set storage plain")
        db.execute(f"create table {r}(name text, id int primary key)")
        db.execute(f"insert into {r} select case when i<>0 then 'r'||i end, i from generate_series(-5,10) i")
        db.execute(
            f"insert into {l} select 'l'||i, i, case when i%7<>0 then i%23-8 end, repeat('x', {800 if wide else 1}) from generate_series(79,1,-1) i"
        )
        for table in (l, r):
            db.execute(f"analyze {table}")
        stmt = f"select x.k, y.name, x.label, x.fk, y.id from {l} x left join {r} y on x.fk=y.id order by x.k limit "
        path = db.execute("explain (format json) " + stmt + "50").fetchone()[0][0]["Plan"]
        assert path["Node Type"] == "Limit", path["Node Type"]
        top = path["Plans"][0]
        assert top["Node Type"] == "Sort", top["Node Type"]
        j = top["Plans"][0]
        assert (j["Node Type"], j["Join Type"], j["Inner Unique"]) == ("Hash Join", "Left", True)

        def row(i):
            fk = i % 23 - 8 if i % 7 else None
            key = fk if fk is not None and -5 <= fk <= 10 else None
            return (i, "r" + str(key) if key else None, "l" + str(i), fk, key)

        for plan in ("force_custom_plan", "force_generic_plan"):
            db.execute("set local plan_cache_mode = " + plan)
            for n in (4, 50, 1, 64, 65, 0):
                c = db.execute(stmt + "%s", (Int8(n),), prepare=True, binary=n == 4)
                assert [col.name for col in c.description] == ["k", "name", "label", "fk", "id"]
                assert c.fetchall() == [row(i) for i in range(1, n + 1)]
        assert db.execute(stmt.replace("x.fk=y.id", "x.fk=y.id and y.id<>1") + "10").fetchall()[8] == (
            9,
            None,
            "l9",
            1,
            None,
        )
        assert db.execute(stmt.replace("order by x.k", "where y.id is not null order by x.k") + "3").fetchall() == [
            row(i) for i in (3, 4, 5)
        ]
        if wide:

            def blocks():
                return db.execute(f"select pg_relation_size('{l}') / current_setting('block_size')::int").fetchone()[0]

            assert 3 <= blocks() <= 16
            # A small memory budget or a larger heap on rebind uses the general plan.
            db.execute("set local work_mem = '64kB'")
            assert db.execute(stmt + "%s", (Int8(50),), prepare=True).fetchall() == [row(i) for i in range(1, 51)]
            db.execute("set local work_mem = '4MB'")
            db.execute(
                f"insert into {l} select 'l'||i, i, case when i%7<>0 then i%23-8 end, repeat('y', 800) from generate_series(80, 220) i"
            )
            assert blocks() > 16
            desc = stmt.replace("order by x.k", "order by x.k desc")
            assert db.execute(desc + "%s", (Int8(4),), prepare=True, binary=True).fetchall() == [
                row(i) for i in range(220, 216, -1)
            ]
            db.execute(f"insert into {l} values ('first', -1, 1, null)")
            assert db.execute(stmt + "%s", (Int8(1),), prepare=True).fetchall() == [(-1, "r1", "first", 1, 1)]
            return
        # Missing attributes and out-of-line values survive slot reuse,
        # non-adjacent keys and a fresh snapshot on the next Bind.
        db.execute(f"alter table {r} add column extra int default 17")
        db.execute(f"update {r} set name=repeat('яё', 6000), extra=null where id=1")
        expanded = stmt.replace("x.fk, y.id", "x.fk, y.id, y.extra")
        for binary in (False, True):
            ans = db.execute(expanded + "%s", (Int8(50),), prepare=True, binary=binary).fetchall()
            want = []
            for i in range(1, 51):
                n, name, label, fk, key = row(i)
                if key == 1:
                    name = "яё" * 6000
                want.append((n, name, label, fk, key, 17 if key is not None and key != 1 else None))
            assert ans == want
        db.execute(f"update {r} set name='new' where id=1")
        assert db.execute(stmt + "%s", (Int8(50),), prepare=True).fetchall()[8][1] == "new"
        db.execute(f"alter table {r} drop constraint {r}_pkey")
        db.execute(f"insert into {r} values ('second',1)")
        ans = db.execute(stmt + "%s", (Int8(50),), prepare=True).fetchall()
        assert sorted(x[1] for x in ans if x[0] == 9) == ["new", "second"]
    finally:
        db.execute("rollback")


if __name__ == "__main__":
    with psycopg.connect(autocommit=True) as db:
        check(db, False)
        check(db, True)
    print("Bounded Hash Join checks passed")
