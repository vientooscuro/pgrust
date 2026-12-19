"""Exercise one saved recordset plan across inline, suspended and failing inputs."""

import json

import psycopg


def check(db):
    db.execute("begin")
    try:
        db.execute("set local plan_cache_mode = force_generic_plan")
        db.execute("set local statement_timeout = '8s'")
        db.execute("""create function pg_temp.order_checksum(items jsonb)
                     returns bigint language plpgsql stable as $$
                     declare
                         r record;
                         position_no bigint := 0;
                         total bigint := 0;
                     begin
                         for r in select j.k, j.v
                                  from jsonb_to_recordset(items) as j(k int, v bigint)
                                  order by j.k desc nulls last, j.v
                         loop
                             position_no := position_no + 1;
                             total := total + position_no * coalesce(r.v, 0);
                         end loop;
                         return total + 100000000000 * position_no;
                     end $$""")

        def fetch(items):
            query = "select pg_temp.order_checksum(%s::jsonb)"
            return db.execute(query, (json.dumps(items),), prepare=True).fetchone()[0]

        def valid(n, base):
            # Distinct keys make the position-weighted total sensitive to both order and amount.
            items = [{"k": i, "v": base + 13 * i} for i in range(n)]
            total = sum(i * r["v"] for i, r in enumerate(reversed(items), 1))
            assert fetch(items) == total + 100000000000 * n

        valid(1, 17)
        valid(0, 0)
        valid(6, -100)
        valid(7, 33)
        valid(2049, -200)
        valid(2, -30)
        db.execute("savepoint bad_value")
        try:
            fetch([{}] * 15 + [{"k": "bad"}])
        except psycopg.Error as exc:
            assert exc.sqlstate == "22P02", exc.sqlstate
        else:
            raise AssertionError("recordset retained an earlier parameter")
        finally:
            db.execute("rollback to savepoint bad_value")
            db.execute("release savepoint bad_value")
        valid(6, 300)
        valid(88, 600)
        valid(0, 0)
        print("ok saved cursor, inline to large and back, error recovery")
    finally:
        db.execute("rollback")


if __name__ == "__main__":
    with psycopg.connect(autocommit=True) as connection:
        check(connection)
