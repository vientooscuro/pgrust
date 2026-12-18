"""Repeated unique probes should reuse only rows from the current bind."""
import sys

import psycopg


def pages(db, q):
    r = db.execute("explain (analyze, timing off, buffers, format json) " + q).fetchone()[0][0]["Plan"]
    def nodes(n):
        yield n["Node Type"]
        for p in n.get("Plans", []):
            yield from nodes(p)

    plan = list(nodes(r))
    assert "Nested Loop" in plan and "Index Scan" in plan and "Memoize" not in plan, plan
    return sum(r.get(f"{kind} {op} Blocks", 0)
               for kind in ("Shared", "Local") for op in ("Hit", "Read"))


def check(db):
    db.execute("begin")
    try:
        db.execute("create temporary table inner_rows(k int primary key, v int)")
        db.execute("""insert into inner_rows
                      select i, case when i <> 7 then i * 100 end from generate_series(1,4096) i""")
        db.execute("analyze inner_rows")
        for name in ("enable_memoize", "enable_hashjoin", "enable_mergejoin"):
            db.execute(f"set local {name} = off")
        db.execute("set local max_parallel_workers_per_gather = 0")
        run = """select sum(t.v) from generate_series(0,4095) s(i)
                 left join inner_rows t on t.k = i / 128 + 1"""
        cycle = """select sum(t.v) from generate_series(0,4095) s(i)
                   left join inner_rows t on t.k = i % 32 + 1"""
        total = 128 * (sum(range(1, 33)) - 7) * 100
        def verify(expected):
            assert db.execute(run, prepare=True).fetchone() == (expected,)
            assert db.execute(cycle, prepare=True).fetchone() == (expected,)

        verify(total)
        reads = pages(db, run)
        cycle_reads = pages(db, cycle)
        db.execute("savepoint modify_inner")
        db.execute("update inner_rows set v = v + 77 where k = 3")
        db.execute("delete from inner_rows where k = 5")
        verify(total + (77 - 500) * 128)
        db.execute("rollback to modify_inner")
        verify(total)
        # Reuse, eviction, missing keys, NULL values and new command IDs.
        db.execute("set local work_mem = '64kB'")
        db.execute("update inner_rows set v = -k where k % 4 = 0")
        varied = """select s.i, t.v from generate_series(0,5999) s(i) left join inner_rows t
                    on t.k = case when i % 23 <> 0 then (i * 47) % 521 end order by i"""
        def value(i):
            k = (i * 47) % 521
            if i % 23 == 0 or k in (0, 7):
                return None
            return -k if k % 4 == 0 else k * 100

        assert db.execute(varied, prepare=True).fetchall() == [(i, value(i)) for i in range(6000)]
        db.execute("update inner_rows set v = k * 100 where k % 4 = 0")
        db.execute("create temporary table projected(k int primary key, a int2, b int8, c bool)")
        db.execute("""insert into projected select k,
                      case when k % 2 <> 0 then k end,
                      case when k % 3 <> 0 then k * 10000000000::int8 end,
                      case when k % 5 <> 0 then k < 0 end
                      from generate_series(-19,19) k""")
        db.execute("analyze projected")
        projected = """select p.a, p.b, p.c from generate_series(0,1560) s(i)
                       left join projected p on p.k = i % 39 - 19 order by i"""
        expected = [(k if k % 2 else None, k * 10**10 if k % 3 else None,
                     k < 0 if k % 5 else None) for k in range(-19, 20)]
        db.execute("declare cached no scroll cursor for " + projected)
        first = db.execute("fetch 257 from cached").fetchall()
        rest = db.execute("fetch all from cached").fetchall()
        assert first + rest == expected * 40 + expected[:1]
        db.execute("close cached")
        mixed = """select s.i, t.v from generate_series(0,359) s(i) left join inner_rows t
                   on t.k = case when i%7 = 3 then null when i%7 = 6 then 0 else i/40+1 end
                   order by i"""
        expected = [(i, None if i % 7 in (3, 6) or i // 40 == 6 else (i // 40 + 1) * 100)
                    for i in range(360)]
        assert db.execute(mixed).fetchall() == expected
        db.execute("create temporary table wide(k int primary key, label text)")
        db.execute("alter table wide alter column label set storage external")
        db.execute("""insert into wide select i,
                   case when i = 3 then null when i = 4 then repeat('abc', 4500)
                   else i::text end from generate_series(1,1024) i""")
        db.execute("analyze wide")
        by_ref = """select s.i, t.label from generate_series(0,159) s(i)
                    left join wide t on t.k = i / 32 + 1"""
        wide_reads = pages(db, by_ref)
        labels = ["1", "2", None, "abc" * 4500, "5"]
        assert sorted(db.execute(by_ref).fetchall()) == [(i, labels[i // 32]) for i in range(160)]
        db.execute("""create temporary table repeated_deferred(
                      k int unique deferrable initially deferred, v int)""")
        db.execute("insert into repeated_deferred values (1,5),(1,8),(2,13)")
        db.execute("set local enable_seqscan=off")
        assert db.execute("""select count(*), sum(t.v) from generate_series(0,7) s(i)
                             join repeated_deferred t on t.k = i / 4 + 1""").fetchone() == (12,104)
        return reads, wide_reads, cycle_reads
    finally:
        db.execute("rollback")


if __name__ == "__main__":
    with psycopg.connect(autocommit=True) as db:
        reads, wide_reads, cycle_reads = check(db)
        if "--expect-reuse" in sys.argv:
            assert reads < 256, reads
            assert wide_reads < 48, wide_reads
            assert cycle_reads < 1024, cycle_reads
        print("Unique probe blocks", reads, wide_reads, cycle_reads)
