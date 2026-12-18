"""Carry an already sorted expression through consecutive merge joins."""

import psycopg


def nodes(plan):
    yield plan
    for c in plan.get("Plans", []):
        yield from nodes(c)


def check(db):
    db.execute("begin")
    db.execute("set local enable_hashjoin=off")
    db.execute("set local enable_nestloop=off")
    db.execute("create temporary table events(i int, d timestamp)")
    db.execute("""
        insert into events values
        (1, '2001-01-01'), (2, '2001-01-02'), (3, '2001-02-01'), (4, null)
    """)
    db.execute("analyze events")
    db.execute("create temporary sequence calls")
    for count in (1, 2, 3):
        group = "select date_part('month', d) as mon, count(*) as hits from events group by 1"
        arms = [f"g{i}" for i in range(count)]
        select = "select v.id, " + ", ".join(f"{a}.hits" for a in arms)
        source = " from (values (1), (1), (2), (3), (null::int)) v(id)"
        joins = "".join(f" left join ({group}) {a} on {a}.mon = v.id" for a in arms)
        sql = select + source + joins + " order by v.id"
        expected = [(i,) + (hits,) * count for i, hits in (
            (1, 2), (1, 2), (2, 1), (3, None), (None, None)
        )]
        plan = db.execute("explain (format json) " + sql).fetchone()[0][0]["Plan"]
        assert sum(n["Node Type"] == "Merge Join" for n in nodes(plan)) == count
        # SQL EXECUTE enters the chosen plan without the wire protocol's
        # retry under an alternative join method.
        db.execute("prepare monthly as " + sql)
        assert db.execute("execute monthly").fetchall() == expected
        db.execute("deallocate monthly")
        plan = db.execute("explain (analyze, timing off, format json) " + sql).fetchone()[0][0]["Plan"]
        assert sum(n["Node Type"] == "Merge Join" for n in nodes(plan)) == count
    db.execute("set local plan_cache_mode=force_generic_plan")
    param = sql.replace("values (1)", "values ($1)")
    db.execute("prepare monthly(int) as " + param)
    for first in (1, 2, 1):
        rows = sorted(expected[1:-1] + [(first,) + (3 - first,) * count])
        assert db.execute(f"execute monthly({first})").fetchall() == rows + [expected[-1]]
    db.execute("deallocate monthly")
    db.execute("declare monthly no scroll cursor for " + sql)
    assert db.execute("fetch 2 from monthly").fetchall() == expected[:2]
    assert db.execute("fetch all from monthly").fetchall() == expected[2:]
    db.execute("close monthly")
    volatile = select + ", nextval('calls')" + source + joins + " order by v.id"
    rows = db.execute(volatile).fetchall()
    assert [r[:-1] for r in rows] == expected
    assert sorted(r[-1] for r in rows) == list(range(1, 6))
    db.execute("rollback")


if __name__ == "__main__":
    with psycopg.connect(autocommit=True) as db:
        check(db)
    print("merge projection checks passed")
