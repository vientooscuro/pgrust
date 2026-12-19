"""Single-build right joins in unnamed extended-query portals. Disposable db only."""

import sys
from uuid import uuid4

import psycopg
from psycopg.types.numeric import Int4, Int8


def error(db, state, sql, args):
    db.execute("savepoint expected_error")
    try:
        db.execute(sql, args, prepare=True).fetchall()
    except psycopg.Error as exc:
        assert exc.sqlstate == state, (exc.sqlstate, state)
    else:
        raise AssertionError("missing " + state)
    finally:
        db.execute("rollback to expected_error")
        db.execute("release expected_error")


def check(db, indexed, ssi=False):
    stem = "probe_" + uuid4().hex
    dim, facts, seq = stem + "_d", stem + "_f", stem + "_s"
    db.execute("begin isolation level serializable" if ssi else "begin")
    try:
        db.execute("set local statement_timeout = '8s'")
        db.execute("set local max_parallel_workers_per_gather = 0")
        for name in ("mergejoin", "nestloop", "bitmapscan", "indexonlyscan"):
            db.execute(f"set local enable_{name} = off")
        db.execute("set local enable_indexscan = " + ("on" if indexed else "off"))
        db.execute(f"create table {dim}(id int primary key, label text)")
        db.execute(f"create table {facts}(id int primary key, fk int, payload text, qty int)")
        db.execute(f"alter table {facts} alter column payload set storage external")
        db.execute(f"insert into {dim} select i, 'd' || i::text from generate_series(1,57) i")
        db.execute(f"""insert into {facts} values (11, 3, repeat('ёж', 2800), 7),
            (12, null, 'n', 2147483647), (13, -1, null, 2147483647),
            (14, 4, 'x', 22), (15, 3, 'bad', 2147483647)""")
        if indexed:
            db.execute(f"insert into {facts} select i, i, 'f', 1 from generate_series(100,4200) i")
        for t in (facts, dim):
            db.execute("analyze " + t)
        body = f"""from {dim} d right join {facts} f on d.id=f.fk
            where f.id=%s::int limit %s::bigint"""
        sql = f"""select f.id, d.id, f.fk, f.payload, d.label,
            case when d.id is null then 0 else f.qty * 2 end,
            coalesce(d.label, f.payload), d.id, f.id {body}"""

        plan = db.execute("explain (format json) " + sql, (Int4(11), Int8(3))).fetchone()[0][0]["Plan"]
        j = plan["Plans"][0]
        assert plan["Node Type"] == "Limit" and j["Node Type"] == "Hash Join"
        assert j["Join Type"] == "Right" and j["Inner Unique"]
        assert [n["Node Type"] for n in j["Plans"]] == ["Seq Scan", "Hash"]
        assert j["Plans"][1]["Plans"][0]["Node Type"] == ("Index Scan" if indexed else "Seq Scan")

        def rows(key, n=3, binary=False):
            return db.execute(
                sql, (Int4(key) if key is not None else None, Int8(n)), prepare=True, binary=binary
            ).fetchall()

        label = "ёж" * 2800
        matched = (11, 3, 3, label, "d3", 14, "d3", 3, 11)
        for mode in ("force_custom_plan", "force_generic_plan"):
            db.execute("set local plan_cache_mode = " + mode)
            assert rows(11, 1, True) == [matched]
            assert rows(12) == [(12, None, None, "n", None, 0, "n", None, 12)]
            assert rows(13) == [(13, None, -1, None, None, 0, None, None, 13)]
            assert rows(14) == [(14, 4, 4, "x", "d4", 44, "d4", 4, 14)]
            assert rows(91) == rows(None) == rows(15, 0) == []
            assert rows(11) == [matched]
        if ssi:
            return
        error(db, "22003", sql, (Int4(15), Int8(1)))
        error(db, "2201W", sql, (Int4(11), Int8(-1)))
        assert db.execute(sql + " offset 1", (Int4(11), Int8(3)), prepare=True).fetchall() == []
        db.execute("savepoint modified")
        db.execute(f"update {facts} set fk = 4 where id = 11")
        assert rows(11)[0][1:3] == (4, 4)
        db.execute("rollback to modified")
        assert rows(11) == [matched]

        # Each proof must be invalidated independently, including in a generic plan.
        db.execute(f"alter table {dim} drop constraint {dim}_pkey")
        db.execute(f"alter table {dim} add primary key (id) deferrable initially deferred")
        db.execute(f"insert into {dim} values (3,'other')")
        assert sorted(r[4] for r in rows(11)) == ["d3", "other"]
        assert len(rows(11, 1)) == 1
        db.execute("rollback to modified")
        assert rows(11) == [matched]
        db.execute(f"alter table {facts} drop constraint {facts}_pkey")
        db.execute(f"alter table {facts} add primary key (id) deferrable initially deferred")
        db.execute(f"insert into {facts} values (11,4,'other',2)")
        assert sorted(r[1] for r in rows(11)) == [3, 4]
        db.execute("rollback to modified")
        assert rows(11) == [matched]

        # A volatile target must never be replayed or skipped.
        db.execute(f"create temporary sequence {seq}")
        volatile = f"select d.id, nextval('{seq}') {body}"
        for key, count, expected in ((91, 1, []), (11, 0, []), (11, 1, [(3, 1)]), (12, 1, [(None, 2)])):
            assert db.execute(volatile, (Int4(key), Int8(count)), prepare=True).fetchall() == expected
    finally:
        db.execute("rollback")


if __name__ == "__main__":
    with psycopg.connect(autocommit=True) as db:
        if "--ssi-only" in sys.argv:
            check(db, False, True)
        else:
            check(db, False)
            check(db, True)
