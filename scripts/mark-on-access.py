#!/usr/bin/env python3
"""Reads that mark pages all visible, and the index-only scans after them.

    mark-on-access.py <conninfo> [paths] [snapshots] [large]

paths: freshly inserted, committed rows, one read by each road to the table, then the Heap Fetches of an index-only scan;
the lines are to be the same on PostgreSQL 19. snapshots: an exported snapshot and a prepared insert (skipped without
max_prepared_transactions) held across the marks. large: a table of more pages than one parallel scan prunes, read again
and again. Exits 1 on a count that differs from the rows' own.
"""
import json
import sys

import psycopg

bad = 0


def check(what, got, want):
    global bad
    if got != want:
        bad += 1
        print(f"WRONG {what}: {got}, not {want}")


def one(c, sql, *args):
    return c.execute(sql, args or None).fetchone()[0]


def index_only(c, table):
    """(rows, heap fetches) of an index-only scan of the table's key."""
    with c.transaction():
        for off in ("seqscan", "bitmapscan"):
            c.execute(f"SET LOCAL enable_{off} = off")
        c.execute("SET LOCAL max_parallel_workers_per_gather = 0")
        plan = one(c, f"EXPLAIN (ANALYZE, FORMAT JSON) SELECT id FROM {table} WHERE id > 0")[0]["Plan"]
    assert plan["Node Type"] == "Index Only Scan", json.dumps(plan)
    return round(plan["Actual Rows"]), round(plan["Heap Fetches"])


def fill(c, table, rows, pad=200):
    c.execute(f"DROP TABLE IF EXISTS {table}")
    c.execute(f"CREATE TABLE {table} (id int, k int, pad text) WITH (autovacuum_enabled = off)")
    c.execute(f"CREATE UNIQUE INDEX ON {table} (id)")
    c.execute(f"INSERT INTO {table} SELECT g, g, repeat('x', {pad}) FROM generate_series(1, {rows}) g")


def off(c, *names):
    c.execute("RESET ALL")
    for n in names:
        c.execute(f"SET enable_{n} = off")


def point_heap(c, t):
    off(c, "indexscan", "bitmapscan", "indexonlyscan")
    check(t, one(c, f"SELECT id FROM {t} WHERE k = %s", 7), 7)


def point_index(c, t):
    off(c, "seqscan", "bitmapscan")
    for i in range(1, 1001, 5):
        check(t, one(c, f"SELECT length(pad) FROM {t} WHERE id = %s", i), 200)


def index_range(c, t):
    off(c, "seqscan", "bitmapscan")
    check(t, one(c, f"SELECT count(pad) FROM {t} WHERE id > 0"), 1000)


def bitmap(c, t):
    off(c, "seqscan", "indexscan", "indexonlyscan")
    check(t, one(c, f"SELECT count(pad) FROM {t} WHERE id > 0"), 1000)


def seq(c, t):
    off(c)
    c.execute("SET max_parallel_workers_per_gather = 0")
    check(t, one(c, f"SELECT count(pad) FROM {t}"), 1000)


def sample(c, t):
    off(c)
    check(t, one(c, f"SELECT count(pad) FROM {t} TABLESAMPLE system (100)"), 1000)


def tid_range(c, t):
    off(c)
    check(t, one(c, f"SELECT count(pad) FROM {t} WHERE ctid >= '(0,0)'"), 1000)


def parallel(c, t, rows=20000):
    off(c)
    for s in ("parallel_setup_cost = 0", "parallel_tuple_cost = 0", "min_parallel_table_scan_size = 0", "max_parallel_workers_per_gather = 4"):
        c.execute(f"SET {s}")
    check(t, one(c, f"SELECT count(pad) FROM {t}"), rows)


def index_only_itself(c, t):
    index_only(c, t)


def written_by_reader(c, t):
    """The read in the transaction that wrote the table marks nothing."""
    with c.transaction():
        c.execute(f"UPDATE {t} SET k = k WHERE id = 1")
        one(c, f"SELECT count(pad) FROM {t}")


def paths(c):
    for f in (point_heap, point_index, index_range, bitmap, seq, parallel, sample, tid_range, index_only_itself, written_by_reader):
        t, rows = f"mark_{f.__name__}", 20000 if f is parallel else 1000
        fill(c, t, rows)
        before = index_only(c, t) if f is seq else None
        f(c, t)
        c.execute("RESET ALL")
        n, fetches = index_only(c, t)
        check(t, n, rows)
        again = index_only(c, t)[1]
        print(f"{f.__name__}: heap fetches {fetches}, then {again}" + (f" ({before[1]} before)" if before else ""))
        # any later read by a query repairs what the first could not
        one(c, f"SELECT count(pad) FROM {t}")
        print(f"{f.__name__}: {index_only(c, t)[1]} after a scan")
        c.execute(f"DROP TABLE {t}")


def snapshots(c, info):
    t = "mark_snapshots"
    fill(c, t, 1000)
    with psycopg.connect(info, autocommit=True) as old, psycopg.connect(info, autocommit=True) as twin:
        old.execute("BEGIN ISOLATION LEVEL REPEATABLE READ")
        snap = one(old, "SELECT pg_export_snapshot()")
        c.execute(f"INSERT INTO {t} SELECT g, g, repeat('x', 200) FROM generate_series(1001, 2000) g")
        c.execute(f"DELETE FROM {t} WHERE id <= 100")
        seq_count = f"SELECT count(pad) FROM {t}"
        check("reader", one(c, seq_count), 1900)
        twin.execute("BEGIN ISOLATION LEVEL REPEATABLE READ")
        twin.execute(f"SET TRANSACTION SNAPSHOT '{snap}'")
        for who, x in (("exporter", old), ("importer", twin)):
            check(who, index_only(x, t)[0], 1000)
            check(who, one(x, seq_count), 1000)
        check("reader", index_only(c, t)[0], 1900)
        old.execute("COMMIT")
        one(c, seq_count)
        # the importer alone holds the horizon now
        check("importer alone", index_only(twin, t)[0], 1000)
        twin.execute("COMMIT")
    one(c, seq_count)
    n, fetches = index_only(c, t)
    check("reader after", n, 1900)
    print(f"snapshots: heap fetches {fetches} once the old snapshots are gone")
    # a horizon is computed anew once another transaction has been
    one(c, "SELECT pg_current_xact_id()::text")
    one(c, seq_count)
    n, fetches = index_only(c, t)
    check("reader later", n, 1900)
    print(f"snapshots: {fetches} after one more transaction and a scan")
    if one(c, "SHOW max_prepared_transactions") == "0":
        print("prepared: skipped")
        return
    for end, rows in (("COMMIT", 2000), ("ROLLBACK", 1000)):
        fill(c, t, 1000)
        with psycopg.connect(info, autocommit=True) as w:
            w.execute("BEGIN")
            w.execute(f"INSERT INTO {t} SELECT g, g, repeat('x', 200) FROM generate_series(1001, 2000) g")
            w.execute("PREPARE TRANSACTION 'mark'")
        for _ in range(2):
            check("prepared", one(c, seq_count), 1000)
            check("prepared", index_only(c, t)[0], 1000)
        c.execute(f"{end} PREPARED 'mark'")
        check("ended", index_only(c, t)[0], rows)
        one(c, seq_count)
        n, fetches = index_only(c, t)
        check("ended", n, rows)
        print(f"prepared, {end}: heap fetches {fetches}")
    c.execute(f"DROP TABLE {t}")


def large(c):
    t, rows = "mark_large", 300000
    fill(c, t, rows)
    left = []
    for _ in range(12):
        parallel(c, t, rows)
        c.execute("RESET ALL")
        n, fetches = index_only(c, t)
        check("large", n, rows)
        left.append(fetches)
        if fetches < 100:
            break
    print(f"large: {one(c, 'SELECT pg_relation_size(%s) / 8192', t)} pages, heap fetches after each parallel scan {left}")
    c.execute(f"DROP TABLE {t}")


info, parts = sys.argv[1], sys.argv[2:] or ["paths", "snapshots", "large"]
with psycopg.connect(info, autocommit=True) as c:
    for p in parts:
        {"paths": lambda: paths(c), "snapshots": lambda: snapshots(c, info), "large": lambda: large(c)}[p]()
sys.exit(1 if bad else 0)
