"""Check an int4 primary-key build in unnamed portals on a disposable database."""
import uuid

import psycopg


def check(db):
    base = "one_build_" + uuid.uuid4().hex
    outer, inner = base + "_o", base + "_i"
    db.execute("begin")
    try:
        for path in ("nestloop", "mergejoin", "bitmapscan", "indexscan", "indexonlyscan"):
            db.execute(f"set local enable_{path} = off")
        db.execute("set local plan_cache_mode = force_custom_plan")
        db.execute(f"create table {outer}(id int primary key, key int, old int, payload text)")
        db.execute(f"create table {inner}(id int primary key, key int, txt text)")
        db.execute(f"alter table {inner} alter column txt set storage external")
        db.execute(f"""insert into {outer}
            select i, case when i in (1,5,15,34) then -7 when i = 3 then null else i end,
                   0, case when i <> 5 then i::text end
            from generate_series(1,50) i""")
        db.execute(f"""insert into {inner} values
            (11,-7,repeat('xy',5100)), (12,null,'a'), (13,-19,null), (14,40,'x')""")
        db.execute(f"alter table {outer} drop column old")
        db.execute(f"alter table {outer} add column late int default 7")
        for name in (outer, inner):
            db.execute(f"analyze {name}")

        query = f"""select o.id, i.txt, o.payload, i.id, o.id, o.late
            from {outer} o right join {inner} i on o.key = i.key
            where i.id = %s::int limit 3"""
        root = db.execute("explain (format json) " + query, (11,)).fetchone()[0][0]["Plan"]
        join = root["Plans"][0]
        assert root["Node Type"] == "Limit" and join["Node Type"] == "Hash Join"
        assert join["Join Type"] == "Right" and join["Inner Unique"]
        assert [n["Node Type"] for n in join["Plans"]] == ["Seq Scan", "Hash"]
        assert join["Plans"][1]["Plans"][0]["Node Type"] == "Seq Scan"

        def rows(key, binary=False):
            return db.execute(query, (key,), prepare=True, binary=binary).fetchall()

        def match(i):
            return (i, "xy" * 5100, str(i) if i != 5 else None, 11, i, 7)

        for binary in (False, True):
            assert rows(11, binary) == [match(i) for i in (1, 5, 15)]
            assert rows(12, binary) == [(None, "a", None, 12, None, None)]
            assert rows(13, binary) == [(None, None, None, 13, None, None)]
            assert rows(14, binary) == [(40, "x", "40", 14, 40, 7)]
            assert rows(17, binary) == []

        def texts(key, binary=False):
            labels = f"""select o.id, o.payload || '/' || i.txt, i.txt || o.payload,
                         i.txt || '', i.txt || ('Ж' || o.payload)
                         from {outer} o right join {inner} i on o.key = i.key
                         where i.id = %s::int limit 3"""
            return db.execute(labels, (key,), prepare=True, binary=binary).fetchall()

        large = "xy" * 5100
        for binary in (False, True):
            assert texts(11, binary) == [
                (i, f"{i}/" + large, large + str(i), large, large + "Ж" + str(i))
                if i != 5 else (5, None, None, large, None) for i in (1, 5, 15)
            ]
            assert texts(12, binary) == [(None, None, None, "a", None)]
            assert texts(13, binary) == [(None, None, None, None, None)]
            assert texts(14, binary) == [(40, "40/x", "x40", "x", "xЖ40")]
            assert texts(17, binary) == []

        db.execute("savepoint before_change")
        db.execute(f"update {inner} set key = 40 where id = 11")
        assert rows(11) == [match(40)]
        assert texts(11) == [(40, "40/" + large, large + "40", large, large + "Ж40")]
        db.execute("rollback to before_change")
        assert rows(11) == [match(i) for i in (1, 5, 15)]

        # Losing the constraint invalidates the proof even with unchanged statistics.
        db.execute(f"alter table {inner} drop constraint {inner}_pkey")
        db.execute(f"insert into {inner} values (14,42,'y')")
        assert sorted(rows(14)) == [(40, "x", "40", 14, 40, 7), (42, "y", "42", 14, 42, 7)]
        db.execute("rollback to before_change")
        assert rows(14) == [(40, "x", "40", 14, 40, 7)]
    finally:
        db.execute("rollback")


if __name__ == "__main__":
    with psycopg.connect(autocommit=True) as conn:
        check(conn)
    print("Single-build portal checks passed")
