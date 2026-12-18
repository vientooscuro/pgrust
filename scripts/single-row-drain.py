"""A Result or aggregate drain may yield one row, a NULL or no row at all."""

import psycopg


def test(db):
    db.execute("begin")
    try:
        db.execute("set local statement_timeout = '4s'")
        db.execute("set local plan_cache_mode = force_generic_plan")
        db.execute("create temporary table one_row(i int, v text)")
        db.execute("insert into one_row values(1,'ю'), (1,null), (3,'x')")
        db.execute("create temporary sequence one_row_calls")

        def scalar(q, params=()):
            return db.execute(q, params or None, prepare=True).fetchall()

        singleton = """select %s::int, nextval('one_row_calls') where %s::boolean"""
        assert scalar(singleton, (17, False)) == []
        assert scalar(singleton, (None, True)) == [(None, 1)]
        assert scalar(singleton, (19, None)) == []
        agg = """select count(*),count(v),sum(i),min(v collate "C"),nextval('one_row_calls')
                from one_row where i >= %s::int having count(*) >= %s::int"""
        assert scalar(agg, (99, 1)) == []
        assert scalar(agg, (99, 0)) == [(0, 0, None, None, 2)]
        assert scalar(agg, (None, 0)) == [(0, 0, None, None, 3)]
        assert scalar(agg, (2, 1)) == [(1, 1, 3, "x", 4)]
        assert scalar(agg, (1, 1)) == [(3, 2, 5, "x", 5)]
        assert scalar("select max(v),min(i) from one_row where i<0") == [(None, None)]
        query = """select t.i,t.s,b.v,nextval('one_row_calls')
                 from (select max(i) as i,sum(i) as s from one_row where i<=%s::int) t
                 left join one_row b on b.i=t.i order by b.v nulls last"""

        def cursor(hi, n):
            with db.cursor(name="one_row_page") as cur:
                cur.execute(query, (hi,))
                result = []
                for _ in range(n):
                    part = cur.fetchmany(1)
                    if not part:
                        break
                    result.extend(part)
                return result

        mult = cursor(1, 4)
        assert [r[:3] for r in mult] == [(1, 2, "ю"), (1, 2, None)]
        assert sorted(r[3] for r in mult) == [6, 7]
        assert cursor(-4, 2) == [(None, None, None, 8)]
        assert cursor(3, 3) == [(3, 5, "x", 9)]
        assert scalar("select currval('one_row_calls')") == [(9,)]
        assert scalar("select count(*) from one_row where i<0 offset 1") == []
        assert scalar("select 1::int, null::text offset 1") == []
        divisor = "select case when %s::boolean then 1 / count(*) else 8 end from one_row where i<0"
        assert scalar(divisor, (False,)) == [(8,)]
        db.execute("savepoint once_error")
        try:
            scalar(divisor, (True,))
            raise AssertionError("a reachable division error was skipped")
        except psycopg.Error as exc:
            assert exc.sqlstate == "22012", exc.sqlstate
            db.execute("rollback to savepoint once_error")
    finally:
        db.execute("rollback")


try:
    with psycopg.connect(autocommit=True, prepare_threshold=None) as c:
        test(c)
except psycopg.Error as exc:
    raise SystemExit("sqlstate " + str(exc.sqlstate)) from None
print("Result and aggregate drains, outer rows, offsets, binds, cursor, nulls and errors ok")
