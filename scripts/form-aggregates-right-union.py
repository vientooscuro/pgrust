"""A grouped append should be a hash build when the mirrored path is legal."""
import psycopg


def nodes(plan):
    yield plan
    for child in plan.get("Plans", []):
        yield from nodes(child)


def check(db):
    db.execute("begin")
    db.execute("set local statement_timeout = '4s'")
    db.execute("set local enable_mergejoin = off")
    db.execute("set local enable_nestloop = off")
    db.execute("create temporary table owners(k int)")
    db.execute("create temporary table amounts(k int, v int)")
    db.execute("insert into owners values (1),(1),(2),(520),(null)")
    db.execute("insert into amounts select i%512,i from generate_series(1,4096) g(i)")
    db.execute("insert into amounts values (null,10),(null,20)")
    db.execute("analyze owners")
    db.execute("analyze amounts")
    sql = """
        select o.k, u.v from owners o left join (
            select k, count(*) as v from amounts group by k
            union all
            select k, max(v)::bigint as v from amounts group by k
        ) u on u.k = o.k order by o.k, u.v
    """
    plan = db.execute("explain (analyze, timing off, format json) " + sql).fetchone()[0][0]["Plan"]
    assert [p["Join Type"] for p in nodes(plan) if p["Node Type"] == "Hash Join"] == ["Left"]
    assert db.execute(sql).fetchall() == [
        (1, 8), (1, 8), (1, 3585), (1, 3585), (2, 8), (2, 3586), (520, None), (None, None)
    ]
    # A plain scan in each arm is supported as a probe, even with more rows on the right.
    scans = "select o.k from owners o left join (select k from amounts union all select k from amounts) u on u.k = o.k"
    plain = db.execute("explain (format json) " + scans).fetchone()[0][0]["Plan"]
    assert any(p.get("Join Type") == "Right" for p in nodes(plain))
    assert len(db.execute(scans).fetchall()) == 50
    db.execute("rollback")


if __name__ == "__main__":
    with psycopg.connect(autocommit=True) as db:
        check(db)
    print("grouped hash join append checks passed")
