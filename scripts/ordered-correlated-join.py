"""Check that an ordered correlated lookup can run for each outer key."""
import psycopg


def check(db):
    db.execute("begin")
    db.execute("create temporary table subscribers(id int primary key)")
    db.execute("create temporary table offers(id int primary key, since_day int, parent int)")
    db.execute("create temporary table selections(id int primary key, who int, offer int)")
    db.execute("insert into subscribers select i from generate_series(1,720) g(i)")
    db.execute("insert into offers select i, 9999-i, i-1 from generate_series(1,10000) g(i)")
    db.execute("insert into selections select i,i%700+1,i from generate_series(1,2100) g(i)")
    db.execute("create index on selections(who)")
    for name in ("subscribers", "offers", "selections"):
        db.execute("analyze " + name)
    stmt = """
        select u.id, (
            select p.id
            from selections s
            join offers o on o.id = s.offer
            left join offers p on p.id = o.parent
            where s.who = u.id
            order by o.since_day
            limit 1
        )
        from subscribers u
        order by u.id
        limit 5
    """
    plan = db.execute('explain (format json) ' + stmt).fetchone()[0][0]['Plan']
    subquery, = [p for p in plan["Plans"][0]["Plans"] if p.get("Parent Relationship") == "SubPlan"]
    # Gravity cannot always restart a separate sorted pipeline under
    # the inner limit. Sort the joined rows on the correlated path.
    assert subquery["Node Type"] == "Limit"
    assert subquery["Plans"][0]["Node Type"] == "Sort", subquery["Plans"][0]["Node Type"]
    assert db.execute(stmt).fetchall() == [(1, 2099), (2, 1400), (3, 1401), (4, 1402), (5, 1403)]
    db.execute("rollback")


if __name__ == "__main__":
    with psycopg.connect(autocommit=True) as conn:
        check(conn)
