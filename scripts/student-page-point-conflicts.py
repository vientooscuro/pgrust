"""Exercise key conflicts during admission, growth, and full-table reuse."""
import struct
import sys

import psycopg


def nodes(n):
    yield n["Node Type"]
    for child in n.get("Plans", []):
        yield from nodes(child)


def bits(number):
    return None if number is None else struct.pack("!d", number)


def check(db):
    db.execute("begin")
    try:
        for knob in ("enable_memoize", "enable_hashjoin", "enable_mergejoin"):
            db.execute(f"set local {knob} = off")
        db.execute("set local max_parallel_workers_per_gather = 0")
        db.execute("set local work_mem = '4MB'")
        db.execute("create temporary table scalar_words(k int primary key, v bigint, f float8)")
        db.execute("""insert into scalar_words
                      select i, case i when 0 then null when 1 then '-9223372036854775808'::bigint
                             when 2 then '9223372036854775807'::bigint
                             else (i-2000)::bigint*10323421561 end,
                             case i when 1 then 'NaN'::float8 when 2 then '-0'::float8
                             when 3 then '-infinity'::float8 when 4 then 'infinity'::float8
                             when 5 then null else i*0.125 end
                      from generate_series(-24,5120) i""")
        db.execute("analyze scalar_words")
        # This stride collides under the multiplicative hash even at 4096 slots.
        join = """ from generate_series(0,4095) g(i) left join scalar_words w
                   on w.k=(i%96)-18 + case when i%192>=96 then 4181 else 0 end"""
        q = "select i, v" + join
        by_key = {k: (v, bits(f)) for k, v, f in db.execute("select k, v, f from scalar_words")}
        values = [by_key[i%96-18+(4181 if i%192>=96 else 0)] for i in range(4096)]
        assert sorted(db.execute(q).fetchall()) == [(i, v) for i, (v, _) in enumerate(values)]
        found = sorted((i, bits(f)) for i, f in db.execute("select i, f" + join))
        assert found == [(i, f) for i, (_, f) in enumerate(values)]
        plan = db.execute("explain (analyze, buffers, timing off, format json) " + q).fetchone()[0][0]["Plan"]
        kinds = list(nodes(plan))
        assert "Nested Loop" in kinds and "Memoize" not in kinds and "Index Scan" in kinds, kinds
        return sum(plan.get(f"{kind} {op} Blocks", 0)
                   for kind in ("Local", "Shared") for op in ("Read", "Hit"))
    finally:
        db.execute("rollback")


if __name__ == "__main__":
    with psycopg.connect(autocommit=True) as db:
        reads = check(db)
        print("Conflicting point blocks", reads)
        if "--expect-reuse" in sys.argv:
            assert reads < 2000, reads
