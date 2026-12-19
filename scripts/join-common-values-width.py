"""Check integer MCV collisions and the sign-extension boundary in both operand orders."""

import collections
import hashlib
import json
import re
import psycopg


def rows(n):
    for i in range(1, n + 1):
        x = i % 43
        k = {0: None, 1: -(1 << 31), 2: (1 << 31) - 1}.get(x, x - 21)
        if i % 101 == 0:
            b = -(1 << 63)
        elif i % 103 == 0:
            b = (1 << 63) - 1
        else:
            b = None if k is None else k + (1 << 32) * ((i // 43) % 2)
        yield dict(k=k, b=b, d=i % 37, t=None if k is None else str(k))


def generate():
    for cmd in ["set local statement_timeout='12s'", "set local max_parallel_workers_per_gather=0"]:
        yield cmd, None, None
    for name, n in (("u", 1100), ("v", 1470)):
        yield (
            f"""create temporary table width_case_{name} as
    select i as id, k,
      case when i%101=0 then '-9223372036854775808'::bigint
           when i%103=0 then '9223372036854775807'::bigint
           else k::bigint+4294967296::bigint*((i/43)%2) end as b,
      date '2000-01-01' + (i%37) as d, k::text as t
    from (select i,(case i%43 when 0 then null when 1 then -2147483648
                when 2 then 2147483647 else i%43-21 end)::integer as k
          from generate_series(1,{n}) g(i)) s""",
            None,
            None,
        )
        yield f"analyze width_case_{name}", None, None
    for a, b, tag in [
        ("k", "k", "int4"),
        ("b", "b", "int8"),
        ("k", "b", "int48"),
        ("b", "k", "int84"),
        ("d", "d", "dates"),
        ("t", "t", "textual"),
    ]:
        one = collections.Counter(r[a] for r in rows(1100) if r[a] is not None)
        two = collections.Counter(r[b] for r in rows(1470) if r[b] is not None)
        total = sum(v * two[k] for k, v in one.items())
        yield f"select count(*) as n from width_case_u x join width_case_v y on x.{a}=y.{b}", tag, total
    for tag, sign, op in [("semi", "", "x.b=y.b"), ("anti", "not ", "y.b=x.b")]:
        rhs = {r["b"] for r in rows(1470) if r["b"] is not None}
        matched = sum(r["b"] in rhs for r in rows(1100))
        yield (
            f"""select count(*) as n from width_case_u x where {sign}exists
    (select 1 from width_case_v y where {op})""",
            tag,
            matched if not sign else 1100 - matched,
        )


def check(db):
    run = db.execute
    run("begin")
    try:
        for query, tag, expected in generate():
            if tag is None:
                run(query)
                continue
            p = run("explain (verbose,costs,format json) " + query, prepare=False).fetchone()[0]
            plan = (json.loads(p) if isinstance(p, str) else p)[0]["Plan"]
            got = run(query, prepare=False).fetchone()[0]
            assert got == expected, (tag, got, expected)
            data = re.sub(r"pg_temp_\d+", "pg_temp", json.dumps(plan, sort_keys=True))
            print(tag, got, hashlib.sha256(data.encode()).hexdigest()[:20])
    finally:
        run("rollback")


if __name__ == "__main__":
    with psycopg.connect(autocommit=True, prepare_threshold=None) as db:
        check(db)
