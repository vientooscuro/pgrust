"""Nested function scans wait for their outer row, including inside an InitPlan."""
import psycopg


def check(db):
    db.execute("begin")
    db.execute("create temporary table rates(id int, x numeric, y numeric)")
    db.execute("insert into rates values (1,11,12),(2,21,22),(3,null,null)")
    field = "(select max(n)::int from unnest(array[c.x,c.y]) n where n > 0)"
    for source, expected in (("rates", [12, 22, None]), ("(select * from rates where false)", [])):
        rows = f"select {field} from {source} c order by c.id"
        assert db.execute(f"select array({rows})").fetchone() == (expected,)
        query = f"with v as materialized ({rows}) select array(select * from v)"
        assert db.execute(query).fetchone() == (expected,)
    # A third level with a fresh array on each rescan.
    nested = f"select (select count({field}) from rates c where c.id <= 3)"
    assert db.execute(nested).fetchone() == (2,)
    # No speculative opening when an outer scan never yields a row.
    bad = "(select sum(n) from unnest(array[1/(c.id-c.id)]) n)"
    assert db.execute(f"select array(select {bad} from rates c where c.id < 0)").fetchone() == ([],)
    try:
        db.execute(f"select array(select {bad} from rates c where c.id = 1)").fetchone()
    except psycopg.errors.DivisionByZero:
        pass
    else:
        raise AssertionError("expected error after the first matching outer row")
    db.execute("rollback")


if __name__ == "__main__":
    with psycopg.connect(autocommit=True) as db:
        check(db)
    print("correlated store initplan checks passed")
