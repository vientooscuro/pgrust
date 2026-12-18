"""Check a page over a materialized union of joined inputs."""
import psycopg


def nodes(plan):
    yield plan
    for child in plan.get("Plans", []):
        yield from nodes(child)


def check(db):
    db.execute("begin")
    db.execute("create temporary table labels(id int primary key, v int)")
    db.execute("insert into labels select i, i * 10 from generate_series(1, 16000) g(i)")
    db.execute("create temporary table first_arm(id int)")
    db.execute("create temporary table last_arm(id int)")
    db.execute("insert into first_arm values (1), (2), (3)")
    db.execute("insert into last_arm select i from generate_series(4, 12000) g(i)")
    for rel in ["labels", "first_arm", "last_arm"]:
        db.execute("analyze " + rel)

    stmt = """
        select u.id, u.v, k.v
        from (
            (select f.id, l.v from first_arm f left join labels l on f.id = l.id order by f.id)
            union all
            (select h.id, l.v from last_arm h left join labels l on h.id = l.id)
        ) u left join labels k on k.id = u.id
    """
    page = " limit 7 offset 1"

    def shape(sql):
        plan = db.execute("explain (analyze, format json) " + sql).fetchone()[0][0]["Plan"]
        return [(n["Node Type"], n.get("Relation Name"), n.get("Actual Rows"), n.get("Actual Loops")) for n in nodes(plan)]

    def expected(rows):
        return [(i, i * 10, i * 10) for i in rows]

    assert db.execute(stmt + page).fetchall() == expected(range(2, 9))
    # Cross the first arm, start after it, and consume no second-arm rows.
    assert db.execute(stmt + " limit 2").fetchall() == expected([1, 2])
    assert db.execute(stmt + " limit 3 offset 5").fetchall() == expected([6, 7, 8])
    more = stmt.replace("union all", "union all (select 0, 0) union all")
    assert db.execute(more + " limit 4 offset 2").fetchall() == [*expected([3]), (0, 0, None), *expected([4, 5])]
    # A filter above the union can discard early matches.
    filtered = stmt + " where k.v = 7000 or u.id = 900 limit 2"
    assert sorted(db.execute(filtered).fetchall()) == expected([700, 900])
    ties = stmt + " order by u.id / 10 fetch first 2 rows with ties"
    assert sorted(db.execute(ties).fetchall()) == expected(range(1, 10))
    plan = shape(stmt + page)
    assert any(rel == "last_arm" and rows <= 8 for _, rel, rows, _ in plan), plan
    db.execute("rollback")


if __name__ == "__main__":
    with psycopg.connect(autocommit=True) as db:
        check(db)
    print("joined union page checks passed")
