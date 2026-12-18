"""Independent, scalar, unfiltered CTE columns can share one lazy read."""
import psycopg


def scans(node):
    n = int(node.get("Parent Relationship") == "InitPlan" and node["Node Type"] == "CTE Scan")
    return n + sum(scans(child) for child in node.get("Plans", []))


def check(db):
    db.execute("begin")
    db.execute("set local plan_cache_mode = force_generic_plan")
    db.execute("create temporary table parts(id int, a int, b text, c numeric)")
    db.execute("insert into parts values (1,42,repeat('x',1000),5.25),(2,null,'abc',null),(2,0,null,11),(3,null,'abc',null)")
    source = "with data as materialized (select a,b,c from parts where id = $1) "
    query = source + "select (select b from data),(select c from data),(select a from data),(select b from data)"
    db.execute("prepare parts_by_id(int) as " + query)
    stmt = "execute parts_by_id(1)"
    expected = ("x" * 1000, 5.25, 42, "x" * 1000)
    assert db.execute(stmt).fetchone() == expected
    assert db.execute("execute parts_by_id(0)").fetchone() == (None,) * 4
    assert db.execute("execute parts_by_id(3)").fetchone() == ("abc", None, None, "abc")
    db.execute("savepoint multiple_rows")
    try:
        db.execute("execute parts_by_id(2)").fetchall()
    except psycopg.errors.CardinalityViolation:
        db.execute("rollback to multiple_rows")
    else:
        raise AssertionError("scalar subquery must reject multiple rows")
    assert db.execute(stmt).fetchone() == expected

    db.execute("prepare guarded(int) as " + source + """
        select case when $1 = 1 then (select a from data) end,
               case when $1 = 3 then (select b from data) end
    """)
    assert db.execute("execute guarded(2)").fetchone() == (None, None)
    assert db.execute("execute guarded(3)").fetchone() == (None, "abc")
    assert db.execute("execute guarded(1)").fetchone() == (42, None)

    # Each reader can see a different subset or a different producer.
    assert db.execute("""
        with data as materialized (select * from parts where id = 2)
        select (select a from data where b is null), (select b from data where a is null),
               (select c from data order by c desc nulls first limit 1)
    """).fetchone() == (0, "abc", None)
    assert db.execute("""
        with x as materialized (select 1 as a, 2 as b), y as materialized (select 3 as a, 4 as b)
        select (select a from x), (select b from y)
    """).fetchone() == (1, 4)
    assert db.execute("""
        with data as materialized (select 8 as a, 9 as b)
        select (select a from data), (select b from data),
               (with data as materialized (select 10 as a, 11 as b)
                select (select a from data) + (select b from data))
    """).fetchone() == (8, 9, 21)
    plan = db.execute("explain (format json) " + stmt).fetchone()[0][0]["Plan"]
    assert scans(plan) == 1, scans(plan)
    db.execute("rollback")


if __name__ == "__main__":
    with psycopg.connect(autocommit=True) as db:
        check(db)
    print("scalar CTE column checks passed")
