"""Grouping by equivalent join keys through an unlabeled subquery."""
import psycopg


def nodes(plan):
    yield plan
    for child in plan.get("Plans", []):
        yield from nodes(child)


def check(db):
    db.execute("begin")
    db.execute("set local statement_timeout = '4s'")
    db.execute("create temporary table departments(id int primary key, label text)")
    db.execute("create temporary table events(id int, dept int, amount int)")
    db.execute("create temporary table comments(id int primary key, tag int)")
    db.execute("""
        insert into departments
        select i,case when i=2 then null else 'D' || i end
        from generate_series(1,2048) g(i)
    """)
    db.execute("""
        insert into events values
        (1,1,6),(1,1,7),(2,1,null),(3,2,0),(4,3,-1),(5,null,8)
    """)
    db.execute("insert into comments values (1,1),(2,1),(3,2)")
    for table in ("departments", "events", "comments"):
        db.execute("analyze " + table)

    for source in ("events", "(select * from events union select * from events)"):
        query = f"""
            select s.*, c.tag
            from (
                select e.dept, d.label, d.id, sum(e.amount)
                from {source} e join departments d on d.id=e.dept
                group by e.dept, d.id, d.label
            ) s left join comments c on c.id=s.dept
            order by 1
        """
        # Regular execution can retry using another join strategy on refusal.
        plan = db.execute("explain (analyze, timing off, format json) " + query).fetchone()[0][0]["Plan"]
        assert any(n.get("Node Type") == "Aggregate" and len(n.get("Group Key", [])) == 1 for n in nodes(plan))
        assert db.execute(query).fetchall() == [(1, "D1", 1, 13, 1), (2, None, 2, 0, 1), (3, "D3", 3, -1, 2)]

    # A constant grouping expression need not determine its input.
    expr = """
        select s.* from (
            select k, lower(label), sum(amount)
            from (values (1,'x',10),(1,'X',12),(2,'X',7)) e(k,label,amount)
            where lower(label)='x' group by k, lower(label)
        ) s order by k
    """
    assert db.execute(expr).fetchall() == [(1, "x", 22), (2, "x", 7)]
    # The inner grouping numbers lower(label) first. The middle ORDER BY
    # uses the same reference number for k, and the outer one for the sum.
    nested = """
        select t.* from (
            select s.* from (
                select k, lower(label) as label, sum(amount) as total
                from (values (1,'X',10),(1,'x',12),(2,'X',7)) e(k,label,amount)
                where lower(label)='x' group by lower(label), k
            ) s order by k
        ) t order by total, k desc
    """
    assert db.execute(nested).fetchall() == [(2, "x", 7), (1, "x", 22)]
    assert db.execute(expr.replace(", sum(amount)", "")).fetchall() == [(1, "x"), (2, "x")]
    db.execute("rollback")


if __name__ == "__main__":
    with psycopg.connect(autocommit=True) as db:
        check(db)
    print("Grouped subquery key checks passed")
