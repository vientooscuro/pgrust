"""Rebind both inputs, then invalidate the callee and table with a held statement."""

import psycopg


def check(db):
    run = db.execute
    run("begin isolation level serializable")
    try:
        run("set local statement_timeout='6s'")
        run("create temporary table rb_entries(id int, v int)")
        run("insert into rb_entries values (1,1),(1,2),(2,4),(3,null)")

        def fn(offset):
            run(f"""create or replace function pg_temp.rb_apply(n bigint, extra int) returns bigint
                language plpgsql stable as $$ begin return n + extra + {offset}; end $$""")

        fn(0)
        run("""create function pg_temp.rb_page(wanted int, extra int) returns bigint
            language sql stable as $$
                select pg_temp.rb_apply(coalesce((select sum(v) from pg_temp.rb_entries where id=wanted), -1::bigint),extra)
            $$""")

        def at(i, n):
            return run("select pg_temp.rb_page(%s::int,%s::int)", (i, n), prepare=True).fetchone()[0]

        for mode in ("auto", "force_custom_plan", "force_generic_plan"):
            run("set local plan_cache_mode = " + mode)
            for i, n, want in [
                (1, 7, 10),
                (1, 8, 11),
                (2, 7, 11),
                (None, 7, 6),
                (3, 1, 0),
                (1, None, None),
                (1, 7, 10),
            ]:
                assert at(i, n) == want
        run("savepoint changed")
        run("update rb_entries set v=v+20 where id=1")
        assert at(1, 7) == 50
        run("rollback to savepoint changed")
        assert at(1, 7) == 10
        run("create index on rb_entries (id)")
        fn(100)
        assert at(1, 7) == 110 and at(2, 7) == 111
        run("delete from rb_entries where id=1")
        assert at(1, 7) == 106
        run("discard plans")
        assert at(1, 7) == 106
        print("ok rebind, same-key update/rollback, function replacement, replan")
    finally:
        run("rollback")


if __name__ == "__main__":
    with psycopg.connect(autocommit=True) as db:
        check(db)
