"""Choose a runnable SQL function plan before calling any of its expressions."""
import psycopg


def check(db):
    db.execute("begin")
    db.execute("create temporary table l(id int)")
    db.execute("create temporary table r(id int)")
    db.execute("insert into l select generate_series(1,128)")
    db.execute("insert into r values (2), (5)")
    db.execute("analyze l")
    db.execute("analyze r")
    db.execute("set local join_collapse_limit=1")
    db.execute("set local from_collapse_limit=1")
    db.execute("set local enable_material=on")
    db.execute("""create function pg_temp.c(i int) returns int language sql stable as
        'select 10 / i from r limit 1'""")
    for source, result in [
        ("lateral (select sum(id)::int as id from r where id>=a.id) b", 18944),
        ("r b", 36608),
    ]:
        db.execute(f"""create or replace function pg_temp.f() returns int language sql stable as $$
            select sum(l.id + t.n)::int from l cross join (
                select pg_temp.c(a.id)+b.id as n from r a cross join {source} offset 0
            ) t
        $$""")
        for _ in range(2):
            assert db.execute("select pg_temp.f()").fetchone() == (result,)
            assert db.execute("show enable_material").fetchone() == ("on",)
    # Both the function and its directly bound body need the same scoped GUCs.
    body = """select sum(l.id + t.n)::int + $1 from l cross join (
        select pg_temp.c(a.id) + b.id as n from r a cross join lateral (
            select sum(id)::int as id from r where id >= a.id
        ) b offset 0
    ) t"""
    db.execute("create function pg_temp.g(int) returns int language sql stable as $$" + body + "$$")
    for mode in ("force_generic_plan", "force_custom_plan"):
        db.execute("set local plan_cache_mode = " + mode)
        for arg in (1, None, 6):
            expected = (None if arg is None else 18944 + arg,)
            for sql in ("select pg_temp.g($1)", body):
                assert db.execute(sql.replace("$1", "%s::int"), (arg,), prepare=True).fetchone() == expected
            assert db.execute("show enable_material").fetchone() == ("on",)
    db.execute("set local plan_cache_mode = auto")
    db.execute("create temporary sequence calls")
    db.execute("""create function pg_temp.one(i int) returns int language sql stable as $$
        select nextval('calls')::int / (v-i) from (values (2), (1)) t(v)
    $$""")
    # Only the first scalar result is requested, and errors must never replay it.
    assert db.execute("select pg_temp.one(1)").fetchone() == (1,)
    db.execute("savepoint before_error")
    try:
        db.execute("select pg_temp.one(2)")
    except psycopg.errors.DivisionByZero:
        db.execute("rollback to savepoint before_error")
    else:
        raise AssertionError("expected error in first row")
    assert db.execute("select last_value from calls").fetchone() == (2,)
    db.execute("rollback")


if __name__ == "__main__":
    with psycopg.connect(autocommit=True) as db:
        check(db)
    print("SQL function start checks passed")
