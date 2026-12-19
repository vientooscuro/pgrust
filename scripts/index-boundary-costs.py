"""Validate full versus prefix btree clauses, partial predicates and GIN costs."""

import hashlib
import json
import re

import psycopg


def check(db):
    run = db.execute
    run("begin")
    try:
        run("set local statement_timeout = '10s'")
        run("set local enable_seqscan = off")
        run("set local max_parallel_workers_per_gather = 0")
        run("create temporary table qb(i int, j int, k int, flags int[])")
        run("""insert into qb select i, i%17, i%9, array[i%7,i%31]
               from generate_series(1,700) g(i)""")
        run("create index qb_key on qb(i,j,k)")
        run("create index qb_part on qb(k) where j > 1")
        run("create index qb_inv on qb using gin(flags)")
        run("analyze qb")

        def flatten(plan):
            yield plan
            for n in plan.get("Plans", []):
                yield from flatten(n)

        def observe(tag, condition, pred, name):
            sql = "select i from qb where " + condition + " order by i"
            plan = run("explain (verbose, costs, format json) " + sql, prepare=False).fetchone()[0]
            p = (json.loads(plan) if isinstance(plan, str) else plan)[0]["Plan"]
            assert run(sql, prepare=False).fetchall() == [(i,) for i in range(1, 701) if pred(i)], tag
            assert any(n.get("Index Name") == name for n in flatten(p)), (
                tag,
                [n.get("Index Name") for n in flatten(p)],
            )
            data = re.sub(r"pg_temp_\d+", "pg_temp", json.dumps(p, sort_keys=True))
            print(tag, hashlib.sha256(data.encode()).hexdigest()[:20])

        observe("complete", "i=300 and j=11", lambda i: i == 300 and i % 17 == 11, "qb_key")
        observe("prefix", "(i,j)>(30,6) and k=5", lambda i: (i, i % 17) > (30, 6) and i % 9 == 5, "qb_key")
        observe("skip", "j=1 and k=5", lambda i: i % 17 == 1 and i % 9 == 5, "qb_key")
        observe("partial", "j>1 and k=7", lambda i: i % 17 > 1 and i % 9 == 7, "qb_part")
        observe("gin", "flags @> array[17]", lambda i: i % 31 == 17, "qb_inv")
    finally:
        run("rollback")


if __name__ == "__main__":
    with psycopg.connect(autocommit=True, prepare_threshold=None) as db:
        check(db)
