"""Check forward SPI loops across empty, nonempty and invalid JSONB binds."""
import psycopg


def install(db):
    db.execute("set local plan_cache_mode = force_generic_plan")
    db.execute("set local time zone 'UTC'")
    db.execute("""create function pg_temp.fold_records(a jsonb, reps integer)
                  returns bigint language plpgsql stable as $$
                  declare x record; i integer; total bigint := 0;
                  begin
                      for i in 1..reps loop
                          for x in
                              select r.n, r.stamp, r.k
                              from jsonb_to_recordset(a) as r(n bigint, stamp timestamptz, k int)
                              order by r.stamp, case when r.n > 0 then 0 else 1 end
                          loop
                              total := 10 * total + coalesce(x.n, 0);
                          end loop;
                          if not found then
                              if x.n is not null then raise exception 'unexpected row'; end if;
                              total := total + 1;
                          end if;
                      end loop;
                      return total;
                  end $$""")


def check(db):
    db.execute("begin")
    try:
        install(db)
        q = "select pg_temp.fold_records(%s::jsonb, %s::int)"
        for value, n, total in [
            ("[]", 40, 40),
            ('[{"n": 3}]', 1, 3),
            (None, 2, 2),
            ('[{"n": -2}, {"n": 3}]', 1, 28),
            ('[{"n": 2, "stamp": "2020-01-01"}, {"n": 1, "stamp": "2019-01-01"}]', 1, 12),
            ("[{}]", 1, 0),
            ("[]", 1, 1),
        ]:
            assert db.execute(q, (value, n), prepare=True).fetchone() == (total,)
        for value, state in [("{}", "22023"), ("null", "22023"), ("[0]", "22023"),
                             ('[{"n": "invalid"}]', "22P02")]:
            db.execute("savepoint invalid_input")
            try:
                db.execute(q, (value, 1), prepare=True)
            except psycopg.Error as error:
                assert error.sqlstate == state, (error.sqlstate, state)
                db.execute("rollback to savepoint invalid_input")
            else:
                raise AssertionError("invalid recordset accepted")
        assert db.execute(q, ("[]", 1), prepare=True).fetchone() == (1,)
        print("SPI JSONB recordset loop passed")
    finally:
        db.execute("rollback")


if __name__ == "__main__":
    with psycopg.connect(autocommit=True) as conn:
        check(conn)
