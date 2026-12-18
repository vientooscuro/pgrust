"""Fold only simple interval literals independent of the session's IntervalStyle."""
import psycopg


def check(db):
    db.execute("begin")
    db.execute("set local timezone='America/New_York'")
    db.execute("create temporary table page_stamp(id int, stamp timestamptz, span text)")
    db.execute("""
        insert into page_stamp values
        (1,'2021-03-13 12:00:00-05', '1 day'),
        (2,'2021-11-06 12:00:00-04', '24 hours'),
        (3,null, null), (4,'-infinity','2 hours')
    """)

    def query(expr):
        return f"""select id, shifted::text from (
            select id, stamp+({expr}) as shifted from page_stamp offset 0
        ) s order by id"""

    def plan(expr):
        result = db.execute("explain (verbose, format json) " + query(expr)).fetchone()[0][0]["Plan"]
        return str(result).lower()

    def measure(expr):
        return db.execute(query(expr)).fetchall()

    for value in ("2 hours", "3hours", "-3 minutes", "+1 week", "1 day", "4 seconds", "0005 months", "-2 years"):
        original = f"('{value}'::text)::interval"
        typed = f"'{value}'::interval"
        assert measure(original) == measure(typed)
        assert "cstring" not in plan(original), value
    assert measure("span::interval") == [
        (1, "2021-03-14 12:00:00-04"), (2, "2021-11-07 11:00:00-05"),
        (3, None), (4, "-infinity"),
    ]
    # Signs on composite inputs change meaning between executions.
    db.execute("""prepare checked as select extract(epoch from span)::int from (
        select ('-1 day 2 hours'::text)::interval as span from page_stamp where id=1 offset 0
    ) s""")
    for style, seconds in (("postgres", -22*3600), ("sql_standard", -26*3600), ("postgres", -22*3600)):
        db.execute("set local intervalstyle='" + style + "'")
        assert db.execute("execute checked").fetchone() == (seconds,)
    db.execute("deallocate checked")
    # Invalid inputs stay lazy. Even a malformed simple-looking unit must
    # not fail until its CASE arm is demanded.
    expr = "case when id=3 then ('1 invalid'::text)::interval else '0'::interval end"
    assert db.execute("select id,(" + expr + ")::text from page_stamp where id=1").fetchall() == [(1,"00:00:00")]
    lazy = "case when id=3 then 1 / extract(epoch from ('0 hours'::text)::interval) else 1 end"
    assert db.execute("select * from (select " + lazy + " from page_stamp where id=1 offset 0) s").fetchone() == (1,)
    db.execute("savepoint bad")
    try:
        db.execute("select " + expr + " from page_stamp where id=3").fetchall()
    except psycopg.errors.InvalidDatetimeFormat:
        db.execute("rollback to bad")
    else:
        raise AssertionError("expected bad interval")
    db.execute("rollback")


if __name__ == "__main__":
    with psycopg.connect(autocommit=True) as db:
        check(db)
