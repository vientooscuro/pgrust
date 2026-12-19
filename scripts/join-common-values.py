"""Synthetic joins with both MCV slots populated. Compare plan fingerprints and exact counts."""

from collections import Counter
import hashlib
import json
import re
import psycopg


def check(db):
    run = db.execute
    run("begin")
    try:
        run("set local statement_timeout='10s'")
        run("set local max_parallel_workers_per_gather=0")
        for name, n, mod in (("u", 1200, 73), ("v", 1900, 89)):
            run(f"""create temporary table slot_case_{name} as
                   select i as id, k, k::bigint as big,
                     date '2020-01-01' + k as d, k::text as txt
                   from (select i,nullif(i%{mod},0)-14 as k from generate_series(1,{n}) a(i)) t""")
            run(f"analyze slot_case_{name}")

        def hist(n, p):
            return Counter(i % p - 14 for i in range(1, n + 1) if i % p)

        lh, rh = hist(1200, 73), hist(1900, 89)
        pairs = sum(num * rh[k] for k, num in lh.items())
        matched = sum(num for k, num in lh.items() if k in rh)

        def case(name, sql, want):
            plan = run("explain (verbose,costs,format json) " + sql, prepare=False).fetchone()[0]
            p = (json.loads(plan) if isinstance(plan, str) else plan)[0]["Plan"]
            got = run(sql, prepare=False).fetchone()[0]
            assert got == want, (name, got, want)
            data = re.sub(r"pg_temp_\d+", "pg_temp", json.dumps(p, sort_keys=True))
            print(name, want, hashlib.sha256(data.encode()).hexdigest()[:20])

        for col in ("k", "big", "d", "txt"):
            case(col, f"select count(*) from slot_case_u u join slot_case_v v on u.{col}=v.{col}", pairs)
        case("heterogeneous", "select count(*) from slot_case_u u join slot_case_v v on u.k=v.big", pairs)
        case(
            "left",
            "select count(*) from slot_case_u u left join slot_case_v v on u.k=v.k",
            pairs + 1200 - matched,
        )
        case(
            "semi",
            "select count(*) from slot_case_u u where exists (select 1 from slot_case_v v where v.k=u.k)",
            matched,
        )
        case(
            "anti",
            "select count(*) from slot_case_u u where not exists (select 1 from slot_case_v v where u.k=v.k)",
            1200 - matched,
        )
        case(
            "clamped",
            "select count(*) from slot_case_u u where exists (select 1 from slot_case_v v where u.k=v.k and v.id<=25)",
            sum(lh[i - 14] for i in range(1, 26)),
        )
    finally:
        run("rollback")


if __name__ == "__main__":
    with psycopg.connect(autocommit=True, prepare_threshold=None) as db:
        check(db)
