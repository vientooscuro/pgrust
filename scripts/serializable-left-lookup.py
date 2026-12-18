"""Two-session SSI checks for left index lookups, on a disposable database only.

Only the generated regular tables are changed. They must be visible from both
sessions. There are no writes to application objects and no server-wide settings.
"""

import sys
import uuid

import psycopg
from psycopg.types.numeric import Int4, Int8


def run(mode):
    with psycopg.connect(autocommit=True) as a, psycopg.connect(autocommit=True) as b:
        for db in (a, b):
            db.execute("set statement_timeout = '6s'")
            db.execute("set lock_timeout = '2s'")
            db.execute("set max_parallel_workers_per_gather = 0")
            for option in (
                "seqscan",
                "bitmapscan",
                "indexonlyscan",
                "memoize",
                "material",
                "hashjoin",
                "mergejoin",
            ):
                db.execute("set enable_" + option + " = off")
            if mode != "pg":
                db.execute("set pgrust.point_path = " + (mode if db is a else "off"))
        prefix = "public.ssi_joins_" + uuid.uuid4().hex
        tables = [prefix + s for s in ("_src", "_dim", "_aux", "_empty", "_guard", "_anchor")]
        src, dim, aux, empty, guard, anchor = tables
        with a.transaction():
            for name in tables:
                a.execute(f"create table {name} (id integer primary key, v integer) with (fillfactor=65)")
            a.execute(f"insert into {src} values (1,10),(2,null),(3,10),(4,20),(5,30),(6,10)")
            a.execute(f"insert into {dim} values (10,100),(30,300)")
            a.execute(f"insert into {aux} values (100,1000),(300,3000)")
            for name in (dim, aux):
                a.execute(f"insert into {name} select i,i from generate_series(1001,1260) as t(i)")
            for name in (guard, anchor):
                a.execute(f"insert into {name} values (1,1)")
            for name in (src, dim, aux):
                a.execute(f"analyze {name}")
        try:
            check(a, b, *tables)
        finally:
            for db in (b, a):
                if db.info.transaction_status != psycopg.pq.TransactionStatus.IDLE:
                    db.execute("rollback")
            with a.transaction():
                for name in tables:
                    a.execute(f"drop table {name}")


def check(a, b, src, dim, aux, empty, guard, anchor):
    begin = "begin isolation level serializable read write"
    witness = f"select v from {guard} where id=1"
    touch = f"update {guard} set v=v+1 where id=1"
    hot = f"update {dim} set v=v where id=10"
    insert = f"insert into {dim} values (20,200)"
    one = f"""select s.id,d.v,case when d.id is null then -1 else d.v end
                 from {src} s left join {dim} d on d.id=s.v"""
    key = one + " where s.id=%s::integer limit %s::bigint"
    page = one + " order by s.id limit %s::bigint"
    reverse = one + " order by s.id desc limit %s::bigint"
    blank = page.replace(dim, empty)
    chain = f"""select s.id,d.v,e.v,case when e.id is null then -1 else e.v end
                  from {src} s left join {dim} d on d.id=s.v left join {aux} e on e.id=d.v
                  order by s.id limit %s::bigint"""
    rows = [(1, 100, 100), (2, None, -1), (3, 100, 100), (4, None, -1), (5, 300, 300), (6, 100, 100)]
    chained = [(i, v, None if v is None else v * 10, -1 if v is None else v * 10) for i, v, _ in rows]
    n = Int8(1)

    def read(stmt, args, want, prepared):
        got = a.execute(stmt, args, prepare=prepared, binary=prepared).fetchall()
        assert got == want, (len(got), len(want))

    def shape(stmt, args, depth):
        p = a.execute("explain (verbose,format json) " + stmt, args, prepare=False).fetchone()[0][0]["Plan"]
        assert p["Node Type"] == "Limit", p["Node Type"]
        q = p["Plans"][0]
        for i in range(depth):
            assert q["Node Type"] == "Nested Loop" and q["Join Type"] == "Left" and q["Inner Unique"], (
                i,
                q["Node Type"],
            )
            outer, inner = q["Plans"]
            assert (
                inner["Node Type"] == "Index Scan"
                and inner["Scan Direction"] == "Forward"
                and "Index Cond" in inner
            ), inner["Node Type"]
            q = outer
        assert q["Node Type"] == "Index Scan", q["Node Type"]

    a.execute(begin)
    a.execute("set local plan_cache_mode=force_custom_plan")
    for stmt, args, depth in (
        (page, (n,), 1),
        (reverse, (n,), 1),
        (key, (Int4(1), n), 1),
        (blank, (n,), 1),
        (chain, (n,), 2),
    ):
        shape(stmt, args, depth)
    a.execute("rollback")

    def trial(name, stmt, args, want, change, *, old=False, success=False, prepared=True):
        phase = "setup"
        code = "00000"
        a.execute(begin)
        b.execute(begin)
        try:
            a.execute("set local plan_cache_mode=" + ("force_generic_plan" if prepared else "force_custom_plan"))
            if old:
                assert a.execute(f"select v from {anchor} where id=1").fetchall() == [(1,)]
            else:
                read(stmt, args, want, prepared)
            assert b.execute(witness).fetchone() is not None
            if old:
                assert b.execute(change).rowcount == 1
                b.execute("commit")
                phase = "a_read"
                read(stmt, args, want, prepared)
                phase = "a_write"
                assert a.execute(touch).rowcount == 1
                phase = "a_commit"
                a.execute("commit")
            else:
                assert a.execute(touch).rowcount == 1
                a.execute("commit")
                phase = "b_write"
                assert b.execute(change).rowcount == 1
                phase = "b_commit"
                b.execute("commit")
        except psycopg.Error as error:
            if phase == "setup" or error.sqlstate != "40001":
                raise
            code = error.sqlstate
        finally:
            for db in (b, a):
                if db.info.transaction_status != psycopg.pq.TransactionStatus.IDLE:
                    db.execute("rollback")
        print(name, phase, code, flush=True)
        assert code == ("00000" if success else "40001"), name

    trial("empty_inner", blank, (n,), [(1, None, -1)], f"insert into {empty} values (10,100)")
    trial("inner_hit", page, (n,), rows[:1], hot, prepared=False)
    trial("reverse_hit", reverse, (Int8(2),), rows[::-1][:2], hot)
    trial("rebind_hit_null_hit_gap", page, (Int8(4),), rows[:4], insert)
    trial("outer_hit", page, (n,), rows[:1], f"update {src} set v=v where id=1")
    trial("chain", chain, (Int8(4),), chained[:4], f"update {aux} set v=v where id=100")
    trial("no_overread", page, (n,), rows[:1], f"update {dim} set v=v where id=30", success=True)
    trial("key_hit", key, (Int4(1), n), rows[:1], hot)
    trial("key_inner_gap", key, (Int4(4), n), rows[3:4], insert)
    trial("key_outer_gap", key, (Int4(8), n), [], f"insert into {src} values (8,30)")
    trial("no_inner_on_null", key, (Int4(2), n), rows[1:2], f"insert into {dim} values (11,110)", success=True)
    trial("no_inner_on_empty", key, (Int4(8), n), [], hot, success=True)
    trial("old_inner", page, (n,), rows[:1], f"update {dim} set v=111 where id=10", old=True)
    trial("old_missing", key, (Int4(4), n), rows[3:4], insert, old=True)
    a.execute(begin)
    a.execute("set local plan_cache_mode=force_generic_plan")
    read(key, (Int4(4), n), [(4, 200, 200)], True)
    read(key, (Int4(1), n), [(1, 111, 111)], True)
    read(key, (Int4(2), n), [(2, None, -1)], True)
    read(page, (Int8(0),), [], True)
    read(page, (Int8(3),), [(1, 111, 111), (2, None, -1), (3, 111, 111)], True)
    a.execute("savepoint p")
    a.execute(f"update {src} set v=20 where id=2")
    read(key, (Int4(2), n), [(2, 200, 200)], True)
    a.execute("rollback to savepoint p")
    read(key, (Int4(2), n), [(2, None, -1)], True)
    a.execute("rollback")
    print("fresh_snapshot_and_rescan ok 00000", flush=True)


if __name__ == "__main__":
    if not __debug__:
        raise SystemExit("run with assertions enabled")
    if len(sys.argv) > 1:
        mode = sys.argv[1]
        assert mode in ("off", "on", "pg")
    else:
        with psycopg.connect(autocommit=True) as db:
            try:
                db.execute("show pgrust.point_path")
                mode = "on"
            except psycopg.errors.UndefinedObject:
                mode = "pg"
    run(mode)
