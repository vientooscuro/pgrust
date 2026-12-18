"""Reusing an admitted SQL body must never replay its CTE or InitPlan values."""
import psycopg


def check(db):
    db.execute("begin")
    db.execute("set local plan_cache_mode = force_generic_plan")
    db.execute("create temporary table ledger(k int, amount int)")
    db.execute("insert into ledger values (1, 4), (1, null), (2, 9), (2, 11)")
    db.execute("""
        create function pg_temp.balance(int) returns bigint language sql stable as $$
            with entries as materialized (
                select amount from pg_temp.ledger where k = $1
            ), billed as materialized (
                select amount * 2 as price from entries where amount > 6
            )
            select (select count(*) from entries) +
                   coalesce((select sum(price) from billed), 0) +
                   (select count(*) from billed)
        $$
    """)
    db.execute("""
        prepare balances(int) as
            select pg_temp.balance(k)
            from (values (1, $1), (2, 2), (3, null::int), (4, 1), (5, $1)) v(n,k)
            order by n
    """)
    assert db.execute("execute balances(1)").fetchall() == [(2,), (44,), (0,), (2,), (2,)]
    assert db.execute("execute balances(3)").fetchall() == [(0,), (44,), (0,), (2,), (0,)]
    db.execute("insert into ledger values (3, 7), (1, 10)")
    assert db.execute("execute balances(3)").fetchall() == [(16,), (44,), (0,), (24,), (16,)]
    # Independent arms may assign the same pipeline number to different producers.
    db.execute("""
        prepare branches(int) as
          (with a as materialized (select amount from ledger where k = $1)
           select 1, (select count(*) from a), coalesce((select sum(amount) from a), 0))
          union all
          (with b as materialized (select amount * 2 as x from ledger where k = $1 and amount > 6)
           select 2, (select count(*) from b), coalesce((select max(x)::bigint from b), -1))
    """)
    assert sorted(db.execute("execute branches(1)").fetchall()) == [(1, 3, 14), (2, 1, 20)]
    assert sorted(db.execute("execute branches(null)").fetchall()) == [(1, 0, 0), (2, 0, -1)]
    assert sorted(db.execute("execute branches(2)").fetchall()) == [(1, 2, 20), (2, 2, 22)]
    db.execute("""
        prepare broken(int) as
          (with a as materialized (select amount from ledger where k = 2)
           select (select count(*) from a) + (select sum(amount) from a))
          union all
          (with b as materialized (select amount / $1 as x from ledger where k = 3)
           select (select sum(x) from b))
    """)
    db.execute("savepoint before_error")
    try:
        db.execute("execute broken(0)").fetchall()
    except psycopg.errors.DivisionByZero:
        db.execute("rollback to before_error")
    else:
        raise AssertionError("the second arm must raise division by zero")
    assert sorted(db.execute("execute broken(1)").fetchall()) == [(7,), (22,)]
    db.execute("rollback")


if __name__ == "__main__":
    with psycopg.connect(autocommit=True) as db:
        check(db)
    print("CTE admission checks passed")
