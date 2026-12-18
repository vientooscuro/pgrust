"""A page over a streaming union arm should price short index lookups."""
import psycopg


def nodes(plan):
    yield plan
    for child in plan.get("Plans", []):
        yield from nodes(child)


def check(db):
    db.execute("begin")
    db.execute("create temporary table labels(id int primary key, v int)")
    db.execute("insert into labels select i, i * 10 from generate_series(1, 20000) g(i)")
    db.execute("create temporary table history(id int, stamp int)")
    db.execute("insert into history select i, i from generate_series(12000, 0, -1) g(i)")
    db.execute("analyze labels")
    db.execute("analyze history")
    stmt = """
        with ordered as (select id from history order by stamp)
        select u.* from (
            select o.id, l.v from ordered o left join labels l on l.id = o.id
            union all select 20001::smallint, null::int
        ) u
    """
    page = " limit 7 offset 1"

    def scans(sql):
        plan = db.execute("explain (format json) " + sql).fetchone()[0][0]["Plan"]
        return [n["Node Type"] for n in nodes(plan) if n.get("Relation Name") == "labels"]

    assert db.execute(stmt + page).fetchall() == [(i, i * 10) for i in range(1, 8)]
    assert db.execute(stmt + " limit 1").fetchall() == [(0, None)]
    assert db.execute(stmt + " where u.id > 11998 limit 3").fetchall() == [
        (11999, 119990), (12000, 120000), (20001, None)
    ]
    assert scans(stmt + page) == ["Index Scan"]
    assert scans(stmt) == ["Seq Scan"]
    assert scans(stmt + " order by u.id desc" + page) == ["Seq Scan"]
    assert scans(stmt.replace("union all", "union") + page) == ["Seq Scan"]
    assert scans(stmt.replace("union all", "except all") + page) == ["Seq Scan"]
    # The arm itself can reject the entire prefix after the lookup.
    filtered = stmt.replace("l.id = o.id", "l.id = o.id where o.id > 100 or l.v is null")
    assert db.execute(filtered + page).fetchall() == [(i, i * 10) for i in range(101, 108)]
    assert scans(filtered + page) == ["Seq Scan"]
    volatile = stmt.replace("o.id, l.v", "o.id, case when random() < 1 then l.v else 0 end")
    assert scans(volatile + page) == ["Seq Scan"]
    unsafe = stmt.replace("o.id, l.v", "o.id, 1 / l.v")
    assert scans(unsafe + page) == ["Seq Scan"]
    # The original projection can concatenate text from the lookup.
    caption = stmt.replace("o.id, l.v", """
        o.id, (case when l.v is null then 'missing' else 'present' end)
          || (case when o.id is null then '' else '!' end)
    """).replace("null::int", "null::text")
    assert db.execute(caption + " limit 2").fetchall() == [(0, "missing!"), (1, "present!")]
    assert scans(caption + page) == ["Index Scan"]
    db.execute("rollback")


if __name__ == "__main__":
    with psycopg.connect(autocommit=True) as db:
        check(db)
    print("fractional union lookup checks passed")
