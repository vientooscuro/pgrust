"""Two-session SSI checks on a disposable database only, using libpq settings.

The reader drives unnamed portals. No retries, waits, external tables or role changes.
The two sessions must see the same regular heaps. A committed writer is necessary
to test the dangerous structure. All committed writes target only the fixture.
"""

import sys
import uuid

import psycopg
from psycopg.types.numeric import Int4, Int8


def run(mode):
    with psycopg.connect(autocommit=True) as a, psycopg.connect(autocommit=True) as b:
        for db in (a, b):
            db.execute("set statement_timeout = '5s'")
            db.execute("set lock_timeout = '2s'")
            db.execute("set enable_seqscan = off")
            db.execute("set enable_bitmapscan = off")
            db.execute("set enable_indexonlyscan = off")
            db.execute("set max_parallel_workers_per_gather = 0")
            if mode != "pg":
                db.execute("set pgrust.point_path = " + (mode if db is a else "off"))
                db.execute("set pgrust.point_portal_keep = on")
        prefix = "public.ssi_probe_" + uuid.uuid4().hex
        src, empty, edge, guard, anchor = (prefix + s for s in ("_src", "_empty", "_edge", "_guard", "_anchor"))
        owned = (src, empty, edge, guard, anchor)
        with a.transaction():
            for name in owned:
                a.execute(f"create table {name} (id integer primary key, v integer) with (fillfactor=65)")
            a.execute(f"insert into {src} values (1,10),(3,30),(5,50)")
            a.execute(f"insert into {guard} values (1,0)")
            a.execute(f"insert into {anchor} values (1,1)")
        try:
            check(a, b, src, empty, edge, guard, anchor)
        finally:
            for db in (b, a):
                if db.info.transaction_status != psycopg.pq.TransactionStatus.IDLE:
                    db.execute("rollback")
            with a.transaction():
                for name in owned:
                    a.execute(f"drop table {name}")


def check(a, b, t, empty, edge, g, anchor):
    hit = f"select id,v from {t} where id=%s::integer limit %s::bigint"
    gap = f"select id,v from {empty} where id=%s::integer limit %s::bigint"
    asc = f"select id,v from {t} order by id limit %s::bigint"
    desc = f"select id,v from {t} order by id desc limit %s::bigint"
    end = f"select id,v from {edge} order by id desc limit %s::bigint"
    begin = "begin isolation level serializable read write"
    touch = f"update {g} set v=v+1 where id=1"
    witness = f"select v from {g} where id=1"
    hot = f"update {t} set v=v where id=1"
    insert = f"insert into {t} values (2,20)"
    first, last = [(1, 10)], [(5, 50)]
    n = Int8(1)

    def read(stmt, args, want, prepared=True):
        rows = a.execute(stmt, args, prepare=prepared, binary=prepared).fetchall()
        assert rows == want, (stmt.split(" from ")[0], len(want), len(rows))

    # Check path shapes outside conflict schedules; a seqscan can mask a missing SIREAD.
    a.execute(begin)
    a.execute("set local plan_cache_mode=force_custom_plan")
    for stmt, args in ((hit, (Int4(1), n)), (gap, (Int4(1), n)), (asc, (n,)), (desc, (n,)), (end, (n,))):
        p = a.execute("explain (format json) " + stmt, args, prepare=False).fetchone()[0][0]["Plan"]
        assert p["Node Type"] == "Limit" and p["Plans"][0]["Node Type"] == "Index Scan", p["Node Type"]
    a.execute("rollback")

    def trial(name, stmt, args, want, change, *, old=False, success=False, sub=False, pre=False, prepared=True):
        # In normal order A reads T, B reads G, A changes G and commits.
        # B then changes T and must see the surviving predicate lock.
        # In reverse order A already has its snapshot when B commits. A must
        # detect the conflict with the newer version, even on an empty result.
        phase = "setup"
        code = "00000"
        a.execute(begin)
        b.execute(begin)
        try:
            a.execute("set local plan_cache_mode=" + ("force_generic_plan" if prepared else "force_custom_plan"))
            if old:
                assert a.execute(f"select v from {anchor} where id=1").fetchall() == [(1,)]
            else:
                if sub:
                    a.execute("savepoint p")
                read(stmt, args, want, prepared)
                if sub:
                    a.execute("rollback to savepoint p")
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
                if pre:
                    assert b.execute(change).rowcount == 1
                a.execute("commit")
                if not pre:
                    phase = "b_write"
                    assert b.execute(change).rowcount == 1
                phase = "b_commit"
                b.execute("commit")
        except psycopg.Error as e:
            if phase == "setup" or e.sqlstate != "40001":
                raise
            code = e.sqlstate
        finally:
            for db in (b, a):
                if db.info.transaction_status != psycopg.pq.TransactionStatus.IDLE:
                    db.execute("rollback")
        print(name, phase, code, flush=True)
        assert code == ("00000" if success else "40001"), name

    trial("empty_endpoint", end, (n,), [], f"insert into {edge} values (1,10)")
    trial("empty_key", gap, (Int4(1), n), [], f"insert into {empty} values (1,10)")
    trial("hit_custom", hit, (Int4(1), n), first, hot, prepared=False)
    trial("hit_generic", hit, (Int4(1), Int8(50)), first, hot)
    trial("gap_generic", hit, (Int4(2), n), [], insert)
    trial("savepoint", hit, (Int4(1), n), first, hot, sub=True)
    trial("commit_pivot", hit, (Int4(1), n), first, hot, pre=True)
    trial("head", asc, (n,), first, hot)
    trial("tail", desc, (n,), last, f"update {t} set v=v where id=5")
    # Do not introduce a false positive by visiting a second tuple after limit.
    trial("unread_asc", asc, (n,), first, f"update {t} set v=v where id=3", success=True)
    trial("unread_desc", desc, (n,), last, hot, success=True)
    trial("limit_zero", asc, (Int8(0),), [], hot, success=True)
    trial("null_key", hit, (None, n), [], hot, success=True)
    trial("old_hit", hit, (Int4(1), n), first, f"update {t} set v=11 where id=1", old=True)
    trial("old_gap", hit, (Int4(2), n), [], insert, old=True)
    trial("old_delete", desc, (n,), last, f"delete from {t} where id=5", old=True)

    # B's committed versions are now visible; A also sees its own writes and
    # preserves the original transaction snapshot across savepoint rollback.
    a.execute(begin)
    a.execute("set local plan_cache_mode=force_generic_plan")
    read(hit, (Int4(1), n), [(1, 11)])
    read(hit, (Int4(2), n), [(2, 20)])
    read(desc, (n,), [(3, 30)])
    a.execute("savepoint p")
    a.execute(f"update {t} set v=12 where id=1")
    read(hit, (Int4(1), n), [(1, 12)])
    a.execute("rollback to savepoint p")
    read(hit, (Int4(1), n), [(1, 11)])
    a.execute("rollback")
    a.execute("begin isolation level serializable read only deferrable")
    read(asc, (Int8(2),), [(1, 11), (2, 20)])
    a.execute("rollback")
    print("fresh_and_own_snapshot ok 00000", flush=True)


if __name__ == "__main__":
    if not __debug__:
        raise SystemExit("run with assertions enabled")
    if len(sys.argv) > 1:
        mode = sys.argv[1]
        assert mode in ("off", "on", "pg")
    else:
        with psycopg.connect(autocommit=True) as db:
            try:
                mode = db.execute("show pgrust.point_path").fetchone()[0]
            except psycopg.errors.UndefinedObject:
                mode = "pg"
        if mode != "pg":
            mode = "on"
    run(mode)
