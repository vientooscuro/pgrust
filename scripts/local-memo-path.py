"""Reuse a single index lookup across competing outer orders only while planning."""

import json
from hashlib import sha256
import psycopg


def walk(n):
    yield n
    for sub in n.get("Plans", ()):
        yield from walk(sub)


def check(db):
    db.execute("begin isolation level serializable")
    try:
        db.execute("set local statement_timeout='6s'")
        db.execute("set local max_parallel_workers_per_gather=0")
        db.execute("create temporary table choice_s(id int primary key, a int, b int, c int)")
        db.execute("create temporary table choice_d(id int primary key, d int not null)")
        db.execute(
            "insert into choice_s select i,case when i%7<>0 then i%15 end,i%16,i%13 from generate_series(1,480) t(i)"
        )
        db.execute("insert into choice_d select i,10*i from generate_series(1,2100) t(i)")
        for key in ("a", "b", "c"):
            db.execute(f"create index on choice_s({key},id)")
        db.execute("analyze choice_s")
        db.execute("analyze choice_d")
        base = """select x.id,d.d,e.d,f.d,g.d from choice_s x
            left join choice_d d on d.id=x.a left join choice_d e on x.b=e.id
            left join choice_d f on f.id=x.c left join choice_d g on x.b=g.id
            where x.id >= %s::integer order by x.id limit 31"""
        plans = sha256()
        values = sha256()

        def probe(stmt, params):
            plan = db.execute("explain (format json) " + stmt, params, prepare=False).fetchone()[0][0]["Plan"]
            plans.update(json.dumps(plan, sort_keys=True, separators=(",", ":")).encode())
            print(
                "nest",
                sum(n["Node Type"] == "Nested Loop" for n in walk(plan)),
                "memo",
                sum(n["Node Type"] == "Memoize" for n in walk(plan)),
            )

        def labels(i, y):
            return 10 * (i % y) if i % y else None

        for policy in ("force_generic_plan", "force_custom_plan"):
            db.execute("set local plan_cache_mode=" + policy)
            for enable in ("on", "off"):
                db.execute("set local enable_memoize=" + enable)
                probe(base, (7,))
                for floor in (7, 477, 481, None, 7):
                    got = db.execute(base, (floor,), prepare=True).fetchall()
                    wanted = (
                        []
                        if floor is None
                        else [
                            (i, labels(i, 15) if i % 7 else None, labels(i, 16), labels(i, 13), labels(i, 16))
                            for i in range(floor, min(481, floor + 31))
                        ]
                    )
                    assert got == wanted
                    values.update(repr(got).encode())
        # The expression on the lateral side is volatile. One call per
        # outer input is observable despite repeating a over and over.
        db.execute("set local enable_memoize=on")
        db.execute("create temporary sequence choice_seq")
        volatile = """select x.id,v.s from choice_s x left join lateral
            (select nextval('pg_temp.choice_seq') as s where x.b is not null offset 0) v on true
            where x.id <= %s::integer order by x.id"""
        for n, lo in ((0, 1), (96, 1), (17, 97)):
            rows = db.execute(volatile, (n,), prepare=True).fetchall()
            assert [i for i, _ in rows] == list(range(1, n + 1))
            assert sorted(j for _, j in rows) == list(range(lo, lo + n))
        # Planner paths are never cached as query results. Invalidate the
        # index and the generic plan, then roll both data and DDL back.
        db.execute("set local plan_cache_mode=force_generic_plan")
        saved = db.execute(base, (7,), prepare=True).fetchall()
        db.execute("savepoint change")
        db.execute("alter table choice_d drop constraint choice_d_pkey")
        db.execute("delete from choice_d")
        assert all(all(v is None for v in r[1:]) for r in db.execute(base, (7,), prepare=True))
        db.execute("rollback to savepoint change")
        assert db.execute(base, (7,), prepare=True).fetchall() == saved
        print("rows", values.hexdigest()[:16], "plan", plans.hexdigest()[:16])
    finally:
        db.execute("rollback")


with psycopg.connect(autocommit=True, prepare_threshold=None) as db:
    check(db)
