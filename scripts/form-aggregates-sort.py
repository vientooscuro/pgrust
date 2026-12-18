"""Keep a unique lookup out of a bounded sort on outer columns."""
import psycopg


def nodes(plan):
    yield plan
    for child in plan.get("Plans", []):
        yield from nodes(child)


def check(db):
    db.execute("begin")
    db.execute("create temporary table labels(id int primary key, v int)")
    db.execute("insert into labels select i, i * 10 from generate_series(1, 20000) g(i)")
    db.execute("create temporary table history(id int, ref int)")
    db.execute("""
        insert into history
        select i, case when i % 4 <> 3 then i % 4 end
        from generate_series(12000, 1, -1) g(i)
    """)
    db.execute("analyze labels")
    db.execute("analyze history")
    stmt = """
        select h.id, h.ref, l.v from history h
        left join labels l on l.id = h.ref
        order by h.id
    """
    stmt = f"""
        with ordered as ({stmt})
        select u.* from (
            select * from ordered
            union all
            select 20001, null::int, null::int
        ) u
    """
    page = " limit 7 offset 1"

    def early(sql):
        plan = db.execute("explain (format json) " + sql).fetchone()[0][0]["Plan"]
        return any(n["Node Type"] == "Nested Loop"
                   and n["Plans"][0]["Node Type"] == "Sort"
                   and n["Plans"][1]["Node Type"] == "Memoize" for n in nodes(plan))

    def expected(i):
        ref = i % 4 if i % 4 != 3 else None
        return i, ref, ref * 10 if ref else None

    assert db.execute(stmt + page).fetchall() == [expected(i) for i in range(2, 9)]
    assert early(stmt + page)
    # Different arm types leave the union in the set-operation planner.
    typed = stmt.replace("select 20001,", "select 20001::smallint,")
    assert db.execute(typed + page).fetchall() == [expected(i) for i in range(2, 9)]
    assert early(typed + page)
    assert not early(typed.replace("union all", "union") + page)
    assert not early(typed.replace("union all", "except all") + page)
    assert not early(typed + " order by u.id desc" + page)
    assert not early(stmt)
    assert not early(stmt.replace("order by h.id", "order by l.v") + page)
    assert not early(stmt.replace("l.v from", "l.v + random() from") + page)
    assert not early(stmt.replace("on l.id = h.ref", "on l.id = h.ref and 1 / l.v < 1") + page)

    # A parent filter can discard an entire prefix. Its input must keep
    # all rows, including the null-extended ones and the second arm.
    filtered = stmt + " where u.id > 11997 or u.id = 20001 limit 4"
    assert db.execute(filtered).fetchall() == [expected(11998), expected(11999), expected(12000), (20001, None, None)]

    # Joined output columns and a computed target must survive setrefs.
    projected = stmt.replace("select u.*", "select u.*, k.v, coalesce(u.v, 0) + u.id")
    projected += " left join labels k on k.id = u.id" + page
    assert db.execute(projected).fetchall() == [
        (*expected(i), i * 10, (expected(i)[2] or 0) + i) for i in range(2, 9)
    ]
    # Different arm types avoid Merge Append so the parent lookup
    # consumes a materialized Append with per-arm counters.
    materialized = projected.replace("select 20001,", "select 20001::smallint,")
    obj = db.execute("explain (analyze, timing off, format json) " + materialized).fetchone()[0][0]
    assert any(n["Node Type"] == "Append" for n in nodes(obj["Plan"]))
    sort = next(n for n in nodes(obj["Plan"]) if n["Node Type"] == "Sort")
    assert sort["Actual Rows"] == 8

    # Replacing the first branch with a shorter ordered source still
    # allows the page to consume the second branch.
    short = materialized.replace("history h", "(select * from history where id < 5) h")
    assert db.execute(short).fetchall() == [
        *((*expected(i), i * 10, (expected(i)[2] or 0) + i) for i in range(2, 5)),
        (20001, None, None, None, 20001),
    ]
    db.execute("rollback")


if __name__ == "__main__":
    with psycopg.connect(autocommit=True) as db:
        check(db)
    print("sorted lookup checks passed")
