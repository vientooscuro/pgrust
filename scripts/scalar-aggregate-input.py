"""Plain aggregate as first, mandatory function argument. Temporary objects only."""

import psycopg


def check(db):
    execute = db.execute

    def one(sql, *args):
        return execute(sql, args, prepare=True).fetchone()[0]

    def error(sql, state):
        execute("savepoint check_error")
        try:
            one(sql)
        except psycopg.Error as exc:
            assert exc.sqlstate == state, exc.sqlstate
        else:
            raise AssertionError("expected " + state)
        finally:
            execute("rollback to savepoint check_error")
            execute("release savepoint check_error")

    execute("begin isolation level serializable")
    try:
        execute("set local statement_timeout = '8s'")
        execute("create temp table feed_items (grp int, id int not null, ord int, v text)")
        execute("alter table feed_items alter column v set storage external")
        execute("create index on feed_items (grp)")
        execute("""insert into feed_items values
            (1,1,null,'a'),(1,4,1,'λ'),(1,3,1,null),(1,2,2,'b'),(2,5,3,repeat('Ж',4096)),(3,6,null,null)""")
        execute("""create function pg_temp.feed_value(a jsonb, n int) returns jsonb
            language plpgsql stable as $$
            begin
                if n is null then return null; end if;
                return a;
            end $$""")
        execute("""create function pg_temp.feed_page(g int, n int) returns jsonb
            language sql stable as $$
                select pg_temp.feed_value(coalesce((
                    select jsonb_agg(jsonb_build_object('i', id, 'v', v) order by ord desc nulls last, id)
                    from pg_temp.feed_items where grp = g
                ), '[]'::jsonb), n)
            $$""")
        expected = {
            1: [dict(i=i, v=v) for i, v in [(2, "b"), (3, None), (4, "λ"), (1, "a")]],
            2: [dict(i=5, v="Ж" * 4096)],
            3: [dict(i=6, v=None)],
            0: [],
            None: [],
        }
        query = "select pg_temp.feed_page(%s::int,%s::int)"
        for mode in ("auto", "force_generic_plan", "force_custom_plan"):
            execute("set local plan_cache_mode = " + mode)
            for g in (1, 0, 2, None, 3, 1, 2, 0, 1):
                assert one(query, g, 1) == expected[g]
            assert one(query, 1, None) is None
        execute("alter table feed_items add column added int default 1")
        assert one(query, 1, 1) == expected[1]
        execute("set local plan_cache_mode = force_generic_plan")
        execute("create temporary sequence feed_calls")
        execute("""create function pg_temp.feed_note(a bigint) returns bigint
            language plpgsql volatile as $$
            begin
                return coalesce(a, 0) * 100 + nextval('pg_temp.feed_calls');
            end $$""")
        execute("""create function pg_temp.feed_order(g int) returns bigint
            language sql volatile as $$
                select pg_temp.feed_note((select max(nextval('pg_temp.feed_calls'))
                    from pg_temp.feed_items where grp = g))
            $$""")
        # Inner calls first, one outer call even for empty input.
        assert one("select pg_temp.feed_order(1)") == 405
        assert one("select pg_temp.feed_order(null)") == 6
        assert one("select pg_temp.feed_order(3)") == 708
        execute("""create function pg_temp.feed_div(n int) returns bigint
            language sql volatile as $$
                select pg_temp.feed_note((select sum(12 / (id - n)) from pg_temp.feed_items where grp = 1))
            $$""")
        error("select pg_temp.feed_div(2)", "22012")
        assert one("select currval('pg_temp.feed_calls')") == 8
        assert one("select pg_temp.feed_div(0)") == 2509
        # Neither grouping nor HAVING guarantees a single row. A Result gate
        # and a non-first argument must keep the original lazy evaluation.
        execute("""create function pg_temp.feed_group(k int) returns bigint
            language sql volatile as $$
                select pg_temp.feed_note((select sum(id) from pg_temp.feed_items where grp <= k group by grp))
            $$""")
        error("select pg_temp.feed_group(2)", "21000")
        execute("""create function pg_temp.feed_gate(k int) returns bigint
            language sql volatile as $$
                select pg_temp.feed_note((select sum(1 / (id - k)) from pg_temp.feed_items)) where k < 0
            $$""")
        assert one("select pg_temp.feed_gate(1)") is None
        execute("""create function pg_temp.feed_case(k int) returns bigint
            language sql volatile as $$
                select pg_temp.feed_note(coalesce(k::bigint,(select sum(1 / (id - 3)) from pg_temp.feed_items)))
            $$""")
        assert one("select pg_temp.feed_case(4)") == 410
        execute("""create function pg_temp.feed_having(k int) returns bigint
            language sql volatile as $$
                select pg_temp.feed_note((select sum(id) from pg_temp.feed_items having count(*) > k))
            $$""")
        assert one("select pg_temp.feed_having(8)") == 11
        assert one("select currval('pg_temp.feed_calls')") == 11
        print("ok ordered jsonb, empty, null, external, replan, volatile order, SQL errors and gates")
    finally:
        execute("rollback")


if __name__ == "__main__":
    with psycopg.connect(autocommit=True) as db:
        check(db)
