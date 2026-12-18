"""Check tiny B-tree estimates across DDL and concurrent growth, isolated servers only.

Two sessions need to see the same committed indexes. All mutations are limited to
randomly named test objects; drop them in finally. Compare hashes between Rust
builds only. PostgreSQL serves as an independent result and lock control.
"""

import hashlib, json, uuid
import psycopg
from psycopg.types.numeric import Int4, Int8


def check(a, b, tag):
    empty = "public." + tag + "_e"
    leaf = "public." + tag + "_l"

    def size(t):
        return b.execute(f"select pg_relation_size('{t}_pkey')").fetchone()[0]

    def plan(label, t, key):
        p = a.execute(
            f"explain (format json, costs true) select k,payload from {t} where k=%s::int",
            (Int4(key),),
            prepare=False,
        ).fetchone()[0][0]["Plan"]
        assert p["Node Type"] == "Index Scan", (label, p["Node Type"])
        norm = json.dumps(p, sort_keys=True).replace(tag, "test")
        print(label, hashlib.sha256(norm.encode()).hexdigest())

    def hit(t, key, expected, wide=False):
        q = f"select k,payload from {t} where k=%s::" + ("bigint" if wide else "integer")
        value = Int8(key) if wide else Int4(key)
        out = a.execute(q, (value,), prepare=True, binary=wide)
        assert [c.type_code for c in out.description] == [23, 23]
        assert out.fetchall() == expected

    a.execute("set enable_seqscan=off")
    a.execute("set enable_bitmapscan=off")
    a.execute("set enable_indexonlyscan=off")
    a.execute("set plan_cache_mode=force_custom_plan")
    page = size(empty)
    assert page > 0 and size(leaf) == 2 * page
    # A fresh session holds the snapshot and the original relation locks.
    a.execute("begin isolation level serializable read write")
    plan("empty", empty, 17)
    plan("leaf", leaf, 17)
    hit(leaf, 1, [(1, 90)])
    hit(empty, 17, [])
    with b.transaction():
        for t in (empty, leaf):
            b.execute(f"insert into {t} select i,i*3 from generate_series(2,1400) as s(i)")
    assert size(empty) > 2 * page and size(leaf) > 2 * page
    for name, t in [("empty", empty), ("leaf", leaf)]:
        plan("growth_" + name, t, 17)
        hit(t, 17, [])
    try:
        b.execute(f"alter table {leaf} add column blocked int")
    except psycopg.Error as exc:
        assert exc.sqlstate == "55P03", exc.sqlstate
        print("ddl_lock", exc.sqlstate)
    else:
        raise AssertionError("missing relation lock")
    a.execute("rollback")
    a.execute("set plan_cache_mode=force_generic_plan")
    for t in (empty, leaf):
        hit(t, 17, [(17, 51)])
        hit(t, 1400, [(1400, 4200)], True)
    with b.transaction():
        b.execute(f"truncate {leaf}")
        b.execute(f"insert into {leaf} values (17,55)")
        b.execute(f"analyze {leaf}")
    assert size(leaf) == 2 * page
    hit(leaf, 17, [(17, 55)])
    hit(leaf, 1400, [], True)
    a.execute("set plan_cache_mode=force_custom_plan")
    plan("rewritten", leaf, 17)
    a.execute("begin")
    a.execute("savepoint rewrite")
    a.execute(f"truncate {leaf}")
    plan("new_storage", leaf, 17)
    hit(leaf, 17, [])
    a.execute("rollback to savepoint rewrite")
    hit(leaf, 17, [(17, 55)])
    plan("restored", leaf, 17)
    a.execute("rollback")
    print("growth, old snapshot, fresh bind, generic, custom and DDL rollback ok")


def main():
    if not __debug__:
        raise SystemExit("assertions required")
    tag = "small_idx_" + uuid.uuid4().hex
    with psycopg.connect(autocommit=True) as a, psycopg.connect(autocommit=True) as b:
        for db in (a, b):
            db.execute("set statement_timeout='7s'")
            db.execute("set lock_timeout='400ms'")
            db.execute("set max_parallel_workers_per_gather=0")
        with b.transaction():
            for suffix in ("_e", "_l"):
                b.execute(f"create table public.{tag}{suffix}(k int primary key,payload int)")
            b.execute(f"insert into public.{tag}_l values(1,90)")
            for suffix in ("_e", "_l"):
                b.execute(f"analyze public.{tag}{suffix}")
        try:
            check(a, b, tag)
        finally:
            for db in (a, b):
                if db.info.transaction_status != psycopg.pq.TransactionStatus.IDLE:
                    db.execute("rollback")
            with b.transaction():
                for suffix in ("_e", "_l"):
                    b.execute(f"drop table public.{tag}{suffix}")


if __name__ == "__main__":
    main()
