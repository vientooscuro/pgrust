"""A window over an already-selected subquery result must not duplicate its SubPlan."""
import psycopg


def nodes(tree):
    yield tree
    for child in tree.get("Plans", []):
        yield from nodes(child)


def check(db):
    db.execute("begin")
    db.execute("create temporary table groups(id int primary key)")
    db.execute("create temporary table items(gid int, n int)")
    db.execute("insert into groups values (1), (2), (3), (4)")
    db.execute("insert into items values (1,2), (1,1), (3,7), (3,7)")
    names = "array(select 10 / i.n from items i where i.gid=g.id order by i.n)"
    sql = (f"with pc as (select g.id, {names} as vals from groups g) "
           "select id, vals, lag(vals) over (order by id), lead(vals) over (order by id) from pc order by id")
    expected = [(1,[10,5],None,[]), (2,[],[10,5],[1,1]), (3,[1,1],[],[]), (4,[],[1,1],None)]
    assert db.execute(sql).fetchall() == expected
    plan = db.execute("explain (format json) " + sql).fetchone()[0][0]["Plan"]
    assert sum(n.get("Parent Relationship") == "SubPlan" for n in nodes(plan)) == 1
    db.execute("insert into items values (4,0)")
    # A filter under the window must still exclude rows that would fail.
    assert db.execute(sql.replace("from pc order", "from pc where id < 4 order")).fetchall() == [
        *expected[:2], (3,[1,1],[],None)]
    try:
        db.execute(sql).fetchall()
    except psycopg.errors.DivisionByZero:
        pass
    else:
        raise AssertionError("expected error in a visible value")
    db.execute("rollback")


if __name__ == "__main__":
    with psycopg.connect(autocommit=True) as db:
        check(db)
    print("window subquery checks passed")
