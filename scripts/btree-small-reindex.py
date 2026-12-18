"""Check small-index estimates across concurrent reindexing on a disposable database.

The two connections share one uniquely named, committed tiny index. All changes
are scoped to that fixture, dropped in finally even if reindex fails midway.
No server parameters, relation OIDs, client inputs or query text are printed.
"""

from concurrent.futures import ThreadPoolExecutor
from time import monotonic, sleep
import hashlib
import json
import uuid

import psycopg
from psycopg.types.numeric import Int4


def run(a, b, name):
    table = "public." + name
    index = table + "_pkey"
    query = f"select payload from {table} where k=%s"

    def oid():
        return a.execute(f"select '{index}'::regclass::oid").fetchone()[0]

    def visible():
        return a.execute(f"select count(*) from pg_catalog.pg_index where indrelid='{table}'::regclass").fetchone()[
            0
        ]

    def verify(label):
        p = a.execute("explain (format json, costs true) " + query, (Int4(7),), prepare=False).fetchone()[0][0][
            "Plan"
        ]
        assert p["Node Type"] == "Index Scan", (label, p["Node Type"])
        assert p["Index Name"] == name + "_pkey"
        encoded = json.dumps(p, sort_keys=True).replace(name, "test").encode()
        found = a.execute(query, (Int4(7),), prepare=True)
        assert [c.type_code for c in found.description] == [23]
        assert found.fetchall() == [(90,)]
        assert a.execute(query, (Int4(9),), prepare=True).fetchall() == []
        print(label, hashlib.sha256(encoded).hexdigest())

    a.execute("set enable_seqscan=off")
    a.execute("set enable_bitmapscan=off")
    a.execute("set enable_indexonlyscan=off")
    a.execute("set plan_cache_mode=force_generic_plan")
    # EXPLAIN only. The reader has neither run nor pinned a plan yet.
    a.execute("begin isolation level serializable read write")
    original = oid()
    bare = a.execute("explain (format json) " + query, (Int4(7),), prepare=False).fetchone()[0][0]["Plan"]
    assert bare["Node Type"] == "Index Scan"
    try:
        b.execute("set lock_timeout='350ms'")
        b.execute("reindex index " + index)
    except psycopg.Error as exc:
        assert exc.sqlstate == "55P03", exc.sqlstate
        print("reindex_lock", exc.sqlstate)
    else:
        raise AssertionError("missing index lock")
    finally:
        a.execute("rollback")
        b.execute("set lock_timeout='5s'")

    verify("initial")
    b.execute("reindex index " + index)
    assert oid() == original
    verify("replaced")
    # READ COMMITTED observes the committed copy in pg_index. An AccessShare
    # lock on the parent prevents the old index from being retired until A ends.
    a.execute("begin isolation level read committed")
    verify("held")
    assert visible() == 1
    with ThreadPoolExecutor(max_workers=1) as workers:

        def rebuild():
            b.execute("reindex index concurrently " + index)

        job = workers.submit(rebuild)
        try:
            deadline = monotonic() + 3.0
            while visible() == 1:
                if job.done():
                    job.result()
                    raise AssertionError("concurrent reindex crossed active reader")
                if monotonic() > deadline:
                    raise AssertionError("concurrent build not observed")
                sleep(0.012)
            assert visible() == 2
            assert not job.done()
            # During the overlap only compare rows. The physical identity of
            # the valid index depends on whether swap has already completed.
            assert a.execute(query, (Int4(7),), prepare=True).fetchall() == [(90,)]
            assert a.execute(query, (Int4(9),), prepare=True).fetchall() == []
        finally:
            a.execute("rollback")
        job.result()
    assert visible() == 1 and oid() != original
    verify("swapped")
    a.execute("set plan_cache_mode=force_custom_plan")
    verify("custom")
    print("normal and concurrent reindex, prepared-plan invalidation and lookup ok")


def main():
    if not __debug__:
        raise SystemExit("assertions required")
    name = "reindex_src_" + uuid.uuid4().hex
    with psycopg.connect(autocommit=True) as a, psycopg.connect(autocommit=True) as b:
        for db in (a, b):
            db.execute("set statement_timeout='10s'")
            db.execute("set lock_timeout='5s'")
            db.execute("set max_parallel_workers_per_gather=0")
        with b.transaction():
            b.execute(f"create table public.{name} (k int primary key,payload int)")
            b.execute(f"insert into public.{name} values(7,90)")
            b.execute(f"analyze public.{name}")
        try:
            run(a, b, name)
        finally:
            for db in (a, b):
                if db.info.transaction_status != psycopg.pq.TransactionStatus.IDLE:
                    db.execute("rollback")
            b.execute(f"drop table public.{name}")


if __name__ == "__main__":
    try:
        main()
    except psycopg.Error as exc:
        raise SystemExit("database error " + str(exc.sqlstate)) from None
