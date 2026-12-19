"""Exercise short circuiting, SQL errors and SQL NULL through a table scan."""

import psycopg


def check(db):
    run = db.execute
    run("begin isolation level serializable")
    try:
        run("set local statement_timeout='6s'")
        run("set local plan_cache_mode = force_generic_plan")
        run("create temporary sequence co_state")
        run("create temporary table co_src(id int, a int, b int, c int, t text)")
        run("""insert into co_src values
            (1,1,0,0,null), (2,null,2,0,'a'), (3,null,null,3,''),
            (4,null,null,null,'x'), (5,null,0,1,null)""")
        run("""create function pg_temp.co_step(n int) returns bigint language plpgsql volatile as $$
            begin
                perform nextval('pg_temp.co_state');
                if n = 0 then perform 12/n; end if;
                return n;
            end $$""")

        def one(sql, *args):
            return run(sql, args, prepare=True).fetchone()[0]

        assert one("select nextval('pg_temp.co_state')") == 1

        def count():
            return one("select currval('pg_temp.co_state')")

        def fail(sql, key):
            run("savepoint expected")
            try:
                one(sql, key)
            except psycopg.Error as exc:
                assert exc.sqlstate == "22012", exc.sqlstate
            else:
                raise AssertionError("a requested arm did not fail")
            run("rollback to savepoint expected")
            run("release savepoint expected")

        q = """select coalesce(pg_temp.co_step(a), pg_temp.co_step(b), pg_temp.co_step(c))
               from co_src where id=%s"""
        for key, expected, n in ((1, 1, 2), (2, 2, 4), (3, 3, 7), (4, None, 10)):
            assert one(q, key) == expected and count() == n
        fail(q, 5)
        assert count() == 12
        exact = """select coalesce(12/b, pg_temp.co_step(c)) from co_src where id=%s"""
        fail(exact, 1)
        assert count() == 12
        assert one(exact, 3) == 3 and count() == 13
        lazy = """select coalesce(a::bigint, (select pg_temp.co_step(0)))
                 from co_src where id=%s"""
        assert one(lazy, 1) == 1 and count() == 13
        fail(lazy, 2)
        assert count() == 14
        rows = run(
            """select id, coalesce('[' || t || ']', case when b is null then '?' else b::text end),
                             coalesce(a,b,c), coalesce(a, b, c, %s::int)
                      from co_src order by id""",
            (9,),
            prepare=True,
        ).fetchall()
        assert rows == [
            (1, "0", 1, 1),
            (2, "[a]", 2, 2),
            (3, "[]", 3, 3),
            (4, "[x]", None, 9),
            (5, "0", 0, 0),
        ]
        print("ok ordered calls, SQL NULL, lazy subplan, 22012 before fallback, bound text")
    finally:
        run("rollback")


if __name__ == "__main__":
    with psycopg.connect(autocommit=True) as db:
        check(db)
