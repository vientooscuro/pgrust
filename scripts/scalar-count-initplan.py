"""Repeated scalar count sublinks should do one lookup at each query level."""
import psycopg


def walk(plan):
    yield plan
    for child in plan.get("Plans", []):
        yield from walk(child)


def check(db):
    db.execute("begin")
    db.execute("create temporary table counts(id int, grp int)")
    db.execute("create temporary table selected(id int primary key, active bool)")
    db.execute("insert into counts values (1,11),(2,11),(3,22),(4,22),(5,22)")
    db.execute("insert into selected values (1,true),(2,false),(3,true),(4,true),(5,false)")
    db.execute("create temporary sequence calls")

    def aggregates(query):
        plan = db.execute("explain (format json) " + query).fetchone()[0][0]["Plan"]
        return sum(n["Node Type"] == "Aggregate" and n.get("Parent Relationship") == "InitPlan"
                   for n in walk(plan))

    joined = "(select count(*) from counts c join selected s on s.id=c.id where s.active and c.grp=(select k from v))"
    prefix = "with v as materialized (select 22 k) "
    query = prefix + "select " + joined + " + " + joined + ", " + joined
    assert db.execute(query).fetchall() == [(4, 2)]
    assert aggregates(query) == 1, aggregates(query)

    # Inlining the CTE repeats its target expression at each use.
    inline = prefix + ", a as (select " + joined + " n) select a.n * a.n + a.n from a"
    assert db.execute(inline).fetchall() == [(6,)]
    assert aggregates(inline) == 1
    plain = "(select count(*) from counts where grp = 11)"
    other = plain.replace("11", "22")
    diff = "select " + plain + ", " + plain + ", " + other
    assert db.execute(diff).fetchall() == [(2, 2, 3)]
    assert aggregates(diff) == 2

    # Neither outer references nor a side effect may be folded together.
    corr = "(select count(*) from counts c where c.grp=x.k)"
    sql = "select " + corr + ", " + corr + " from (values (11),(22),(null::int)) x(k)"
    assert db.execute(sql).fetchall() == [(2, 2), (3, 3), (0, 0)]
    effect = "(select count(*) from counts where nextval('calls') <= 5)"
    pair = "select " + effect + ", " + effect
    assert db.execute(pair).fetchall() == [(5, 0)]
    assert aggregates(pair) == 2
    db.execute("rollback")


if __name__ == "__main__":
    with psycopg.connect(autocommit=True) as db:
        check(db)
    print("scalar count initplan checks passed")
