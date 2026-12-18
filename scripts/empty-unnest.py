"""Exercise SPI array and integer sum initplans across changing inputs."""
import psycopg


def check(db):
    db.execute("begin")
    try:
        db.execute("create temporary table item (n bigint, k timestamptz, v timestamptz)")
        db.execute("set local time zone 'UTC'")
        db.execute("set local plan_cache_mode = force_generic_plan")
        db.execute("""create function pg_temp.filtered(a pg_temp.item[], cutoff timestamptz)
                      returns pg_temp.item[] language plpgsql stable as $$
                      declare result pg_temp.item[];
                      begin
                          result := array(select t from unnest(a) t
                                          where t.k >= cutoff and t.n > 0
                                          order by t.k, t.v);
                          return result;
                      end $$""")
        db.execute("""create function pg_temp.folded(a pg_temp.item[])
                      returns numeric language plpgsql stable as $$
                      begin
                          return coalesce((select sum(t.n) from unnest(a) t), 17.25);
                      end $$""")
        db.execute("""create function pg_temp.repeated(a pg_temp.item[], reps int)
                      returns numeric language plpgsql stable as $$
                      declare
                          r pg_temp.item[];
                          cutoff timestamptz := '2000-01-01';
                          v numeric;
                          rs numeric := 0;
                      begin
                          for i in 1..reps loop
                              r := array(select t from unnest(a) t
                                         where t.k >= cutoff and t.n > 0 order by t.k, t.v);
                              v := coalesce((select sum(t.n) from unnest(r) t), 0);
                              rs := rs + v;
                          end loop;
                          return rs;
                      end $$""")
        full = """array[row(1,'2024-05-01','2024-01-02')::pg_temp.item,
                        row(-1,'2024-05-02',null)::pg_temp.item,
                        row(3,'2024-05-01','2024-01-01')::pg_temp.item, null::pg_temp.item,
                        row(2,'2024-02-29',null)::pg_temp.item]"""
        cases = [
            ("'{}'::pg_temp.item[]", [], 17.25),
            (full, [2, 3, 1], 5),
            ("null::pg_temp.item[]", [], 17.25),
            ("array[null::pg_temp.item]", [], 17.25),
            ("array[row(-2, null, null)::pg_temp.item]", [], -2),
            ("array[row(7, '2000-01-01', null)::pg_temp.item]", [7], 7),
            ("array[row(8, '1999-12-31', null)::pg_temp.item]", [], 8),
            ("array[row(null, '2024-05-01', null)::pg_temp.item]", [], 17.25),
            ("array_fill(row(9, '2025-01-01', null)::pg_temp.item, array[1], array[-7])", [9], 9),
            (full, [2, 3, 1], 5),
            ("'{}'::pg_temp.item[]", [], 17.25),
        ]
        for value, expected, total in cases:
            query = f"""with r as (select pg_temp.filtered({value}, '2000-01-01') as f)
                        select array(select x.n from unnest(f) x), array_ndims(f),
                               pg_temp.folded({value}), pg_temp.repeated({value}, 5) from r"""
            row = db.execute(query, prepare=True).fetchone()
            assert row == (expected, 1 if expected else None, total, 5 * sum(expected)), row

        # Keep one sorted row. A non-default input lower bound is lost
        # when the ARRAY subquery constructs a fresh one-based result.
        db.execute("""create function pg_temp.ordered(a pg_temp.item[])
                      returns pg_temp.item[] language plpgsql stable as $$
                      begin return array(select i from unnest(a) i order by i.k desc, i.n); end $$""")
        q = """select array_lower(v, 1), (v[1]).n from
               (select pg_temp.ordered(array_fill(row(13, now(), null)::pg_temp.item,
                                                  array[1], array[-11])) as v) s"""
        assert db.execute(q).fetchone() == (1, 13)

        # Neither coalesce's fallback expression nor an aggregate with an
        # initial value is equivalent to a constant on zero rows.
        db.execute("""create function pg_temp.guarded(a integer[], b integer)
                      returns bigint language plpgsql stable as $$
                      begin return coalesce((select sum(i) from unnest(a) i), 8 / b); end $$""")
        db.execute("""create function pg_temp.counted(a integer[])
                      returns bigint language plpgsql stable as $$
                      begin return coalesce((select count(i) from unnest(a) i), 21); end $$""")
        assert db.execute("select pg_temp.counted('{}'), pg_temp.guarded(array[5], 0)").fetchone() == (0, 5)
        db.execute("savepoint failure")
        try:
            db.execute("select pg_temp.guarded('{}', 0)")
        except psycopg.errors.DivisionByZero:
            db.execute("rollback to savepoint failure")
        else:
            raise AssertionError("coalesce fallback was skipped")
        assert db.execute("select pg_temp.guarded('{}', 2)").fetchone() == (4,)
        print("SPI array and sum initplans passed")
    finally:
        db.execute("rollback")


if __name__ == "__main__":
    with psycopg.connect(autocommit=True) as conn:
        check(conn)
