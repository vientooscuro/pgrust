"""Keep mandatory repeated scalar subqueries below a page projection."""

import psycopg


def walk(node):
    yield node
    for child in node.get("Plans", []):
        yield from walk(child)


def check(db):
    db.execute("begin")
    db.execute("create temporary table requests (id int, quota int, previous int)")
    db.execute("insert into requests values (1,1,2),(2,4,null),(1,1,2),(3,0,4),(4,null,1)")
    db.execute("create temporary table entries (owner int, kind int, hidden boolean)")
    db.execute("insert into entries values (1,1,null),(1,2,false),(2,1,false),(2,1,true),(null,1,null)")
    db.execute("analyze requests")
    db.execute("analyze entries")

    def query(count="count(1)", output="case when left_over<0 then 0 else left_over end",
              tail="limit 50"):
        def subquery(k):
            return f"""(select {count} from entries e where e.owner=r.id and e.kind in ({k},9)
                and (e.hidden is null or not e.hidden))"""
        return f"""with projected as (select r.id,
            ((r.quota-{subquery(1)})-case when r.previous is null then 0 else {subquery(2)} end)::int as left_over
            from requests r)
            select id, {output} as n from projected {tail}"""

    def sites(q):
        plan = db.execute("explain (format json) " + q).fetchone()[0][0]["Plan"]
        return sum(n.get("Parent Relationship") == "SubPlan" for n in walk(plan))

    expected = [(1, 0), (1, 0), (2, 3), (3, 0), (4, None)]
    q = query()
    assert sorted(db.execute(q).fetchall()) == expected
    assert db.execute(query(tail="limit 0")).fetchall() == []
    assert sorted(db.execute(query(count="count(e.kind)")).fetchall()) == expected
    db.execute("set local plan_cache_mode=force_generic_plan")
    db.execute("prepare page(bigint) as " + query(tail="limit $1"))
    assert sites("execute page(50)") == 2
    assert sorted(db.execute("execute page(null)").fetchall()) == expected
    db.execute("savepoint negative_limit")
    try:
        db.execute("execute page(-1)")
    except psycopg.Error as e:
        assert e.sqlstate == "2201W"
    else:
        raise AssertionError("negative limit accepted")
    db.execute("rollback to negative_limit")
    for n in (50, 0, 1, 50):
        rows = db.execute(f"execute page({n})").fetchall()
        assert len(rows) == min(n, 5)
        if n == 50:
            assert sorted(rows) == expected
    db.execute("deallocate page")

    # The first evaluated operand must read the column unconditionally.
    db.execute("create temporary sequence calls")
    volatile = query(count="count(nextval('calls'))")
    assert sorted(db.execute(volatile).fetchall()) == expected
    assert db.execute("select last_value from calls").fetchone() == (5,)
    skipped = query(output="case when id=2 then left_over else 0 end")
    skipped = skipped.replace("r.quota-", "8 / (r.id-1)-")
    assert sorted(db.execute(skipped).fetchall()) == [(1, 0), (1, 0), (2, 7), (3, 0), (4, 0)]
    assert sites(q) == 2
    assert sites(query(count="count(e.kind)")) == 2
    for other in (
        query(tail="where id>1 limit 50"),
        query(tail="order by id limit 50"),
        query(tail="limit 50 offset 1"),
        query(tail="limit 25+25"),
        query(count="count(e.kind + 0)"),
    ):
        assert sites(other) == 4
    db.execute("rollback")


if __name__ == "__main__":
    with psycopg.connect(autocommit=True, prepare_threshold=None) as db:
        check(db)
    print("case projection checks passed")
