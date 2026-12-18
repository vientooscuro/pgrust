"""Repeated reads of the same materialized CTE column share a scalar initplan."""
import psycopg


def cte_reads(plan):
    scan = plan.get("Node Type") == "CTE Scan" and plan.get("Parent Relationship") == "InitPlan"
    return int(scan) + sum(cte_reads(child) for child in plan.get("Plans", []))


def check(db):
    def reads(query):
        return cte_reads(db.execute("explain (format json) " + query).fetchone()[0][0]["Plan"])

    prefix = "with v as materialized (select 31 a, 37 b) select "
    # Independent siblings, well beyond the maximum number of nested executions.
    wide = prefix + ", ".join(["(select a from v)", "(select b from v)"] * 45)
    assert reads(wide) == 2, reads(wide)
    assert db.execute(wide).fetchone() == (31, 37) * 45
    distinct = ("with a as materialized (select 1 k), b as materialized (select 2 k) "
                "select (select k from a), (select k from b), (select k from a)")
    assert reads(distinct) == 2
    assert db.execute(distinct).fetchone() == (1, 2, 1)
    empty = "with v as materialized (select 1 a where false) select (select a from v), (select a from v)"
    assert db.execute(empty).fetchone() == (None, None)
    db.execute("begin")
    db.execute("create temporary sequence s")
    effect = "(select a from v where nextval('s')=1)"
    assert db.execute(prefix + effect + ", " + effect).fetchone() == (31, None)
    # The body is evaluated once by the CTE, even for a volatile producer.
    single = "with v as materialized (select nextval('s') a) select (select a from v), (select a from v)"
    assert db.execute(single).fetchone() == (3, 3)
    assert db.execute("select last_value from s").fetchone() == (3,)
    db.execute("rollback")
    multi = "with v(a) as materialized (values (1),(2)) select (select a from v), (select a from v)"
    try:
        db.execute(multi).fetchone()
    except psycopg.errors.CardinalityViolation:
        pass
    else:
        raise AssertionError("expected scalar subquery cardinality error")


if __name__ == "__main__":
    with psycopg.connect(autocommit=True) as db:
        check(db)
    print("scalar CTE initplan checks passed")
