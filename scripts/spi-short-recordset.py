"""Check recordset casts, hidden fields and SQL error order on forward SPI fetches."""

import json
import psycopg


def check(db):
    db.execute("begin")
    try:
        db.execute("set local statement_timeout = '8s'")
        db.execute("set local time zone 'UTC'")
        db.execute("""create function pg_temp.byvalue_page(j jsonb)
                returns text language plpgsql stable as $$
                declare r record; result text := '';
                begin
                    for r in
                        select x."Key", x.v, x.tm, x."Key" as again,
                               case when x.v > 0 then 0
                                    when x."Key" < 0::bigint then 1
                                    else null::int end as grade
                        from jsonb_to_recordset(j)
                           as x("Key" int, v bigint, tm timestamptz(0), unused int)
                        order by grade nulls last, x.tm desc nulls first, x."Key"
                    loop
                        result := result || coalesce(r.grade::text, '-') || ',' ||
                                  coalesce(r.again::text, '-') || ',' ||
                                  coalesce(r.v::text, '-') || ',' ||
                                  coalesce(extract(epoch from r.tm)::bigint::text, '-') || '|';
                    end loop;
                    return result;
                end $$""")
        query = "select pg_temp.byvalue_page(%s::jsonb)"

        def run(items):
            return db.execute(query, (json.dumps(items),), prepare=True).fetchone()[0]

        group = [
            {"Key": -1, "v": 0, "tm": "1970-01-01 02:00:00.99+02"},
            {"Key": 0, "v": "15"},
            {"Key": -1, "v": 4, "tm": "1970-01-01 00:00:00+00"},
            {"Key": 3, "v": None},
            {"Key": 1, "v": "9", "tm": "1970-01-01 00:00:06+00"},
            {"Key": -3, "v": -2},
        ]
        expected = "0,0,15,-|0,1,9,6|0,-1,4,0|1,-3,-2,-|1,-1,0,1|-,3,-,-|"
        for mode in ("force_generic_plan", "force_custom_plan"):
            db.execute("set local plan_cache_mode = " + mode)
            assert run(group) == expected
            assert run([{}]) == "-,-,-,-|"
            assert run([]) == ""
            assert run(group + [{"Key": 4}]) == expected + "-,4,-,-|"
            for items, state in [
                ([{"unused": "bad"}, 1], "22P02"),
                ([{}, {"unused": 2147483648}], "22003"),
                ([{}, []], "22023"),
                ([{"v": "bad", "unused": 2147483648}], "22P02"),
                ([{}, {"tm": "invalid"}], "22007"),
            ]:
                db.execute("savepoint broken")
                try:
                    run(items)
                except psycopg.Error as exc:
                    assert exc.sqlstate == state, (exc.sqlstate, state)
                else:
                    raise AssertionError("unused column was not converted")
                finally:
                    db.execute("rollback to savepoint broken")
                    db.execute("release savepoint broken")
            assert run(group) == expected
        print("ok jsonb recordset typed keys, nulls, typmod, hidden casts and error order")
    finally:
        db.execute("rollback")


if __name__ == "__main__":
    with psycopg.connect(autocommit=True) as connection:
        check(connection)
