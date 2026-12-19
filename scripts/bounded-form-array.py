"""The scalar-reader estimate may charge fixed array constructors only."""

import json
import psycopg

keys = (3, 1, 0, 5, 4, 6, 7, 2, 8, 9, 10, 11, 12, 13, 3, 13, 0, 9)
readers = ",".join(f"(select sum(n) from cells where k={k})" for k in keys)
header = """with cells as materialized (
              select k, sum(v) as n from form_ar group by k)
          select """
expected = tuple(sum(i for i in range(1, 384) if i % 13 == k) or None for k in keys)


def check(db):
    db.execute("begin")
    try:
        db.execute("set local statement_timeout='5s'")
        db.execute("set local plan_cache_mode=force_generic_plan")
        db.execute("create temporary table form_ar(k int,v int)")
        db.execute("insert into form_ar select i%13,i from generate_series(1,383)i")
        db.execute("analyze form_ar")

        def probe(src, vals, total):
            sql = header + f"(select sum(v) from {src} as u(v) where v<>0)," + readers
            rows = db.execute(sql, vals, prepare=True, binary=True).fetchall()
            assert rows == [(total, *expected)]

        small = "unnest(array[%s::int,%s::int,%s::int,%s::int])"
        for vals, total in (((0, None, -9, 3), -6), ((None,) * 4, None), ((2, 2, 2, 2), 8)):
            probe(small, vals, total)
        # Two dimensions, variable cardinality, and a guessed JSONB SRF
        # all use the regular planner estimate or synchronous compiler.
        probe("unnest(array[array[%s::int,7],array[null,2]])", (-2,), 7)
        data = list(range(4096))
        for vals in ([], data, [None, 0, -1]):
            probe("unnest(%s::int[])", (vals,), sum(x for x in vals if x) or None)
        query = header + "(select count(*) from jsonb_array_elements(%s::jsonb))," + readers
        for vals in ([1, 2], data, []):
            rows = db.execute(query, (json.dumps(vals),), prepare=True).fetchall()
            assert rows == [(len(vals), *expected)]
    finally:
        db.execute("rollback")


with psycopg.connect(autocommit=True, prepare_threshold=None) as db:
    check(db)
print("checked fixed and multidimensional arrays, unbounded rebind and JSONB, shared CTE readers")
