"""Check SPI whole-row arrays across the local sort and fallback boundaries."""
import psycopg

def check(db):
    db.execute("begin")
    try:
        db.execute("create temporary table rank_item (v bigint, stamp timestamptz, pos int)")
        db.execute("set local plan_cache_mode = force_generic_plan")
        db.execute("set local time zone 'UTC'")
        db.execute("""create function pg_temp.ranked(a pg_temp.rank_item[], cutoff timestamptz)
                      returns pg_temp.rank_item[] language plpgsql stable as $$
                      begin
                          return array(select x from unnest(a) x
                                       where x.stamp >= cutoff and x.v > 0
                                       order by x.stamp, x.pos desc);
                      end $$""")
        db.execute("""create function pg_temp.ranked_all(a pg_temp.rank_item[])
                      returns pg_temp.rank_item[] language plpgsql stable as $$
                      begin
                          return array(select x from unnest(a) x order by x.v desc);
                      end $$""")
        db.execute("""create function pg_temp.grow(n int)
                      returns bigint[] language plpgsql stable as $$
                      declare a pg_temp.rank_item[] := '{}'; old pg_temp.rank_item[]; i int;
                      begin
                          for i in 1..n loop
                              old := a;
                              a := a || row(i, '2020-01-01', i)::pg_temp.rank_item;
                              a := array(select x from unnest(a) x order by x.stamp, x.pos desc);
                              if cardinality(old) <> i - 1 or (i > 1 and (old[1]).v <> i - 1) then
                                  raise exception 'input changed';
                              end if;
                          end loop;
                          return array(select x.v from unnest(a) x);
                      end $$""")
        db.execute("""create function pg_temp.ranked_shift()
                      returns pg_temp.rank_item[] language plpgsql stable as $$
                      declare
                          a pg_temp.rank_item[] := array_fill(row(2, now(), 2)::pg_temp.rank_item, array[3], array[-5]);
                      begin
                          a[-5] := row(1, now(), 1)::pg_temp.rank_item;
                          a[-4] := row(3, now(), 3)::pg_temp.rank_item;
                          return array(select x from unnest(a) x order by x.v desc);
                      end $$""")
        db.execute("""create function pg_temp.ranked_throw(a pg_temp.rank_item[])
                      returns pg_temp.rank_item[] language plpgsql stable as $$
                      begin
                          return array(select x from unnest(a) x where 4 / x.pos > 0 order by x.pos);
                      end $$""")
        for n in (0, 1, 2, 8, 9, 3):
            result = db.execute("select pg_temp.grow(%s::int)", (n,), prepare=True).fetchone()
            assert result == (list(range(n, 0, -1)),), (n, result)
        def row(v,stamp,pos):
            v = 'null' if v is None else "'" + str(v) + "'"
            k = 'null' if stamp is None else "'" + stamp + "'"
            p = 'null' if pos is None else str(pos)
            return f"row({v}::bigint,{k},{p})::pg_temp.rank_item"
        def rows(expr):
            return db.execute(f"""select array_lower(a, 1), array(select x.v from unnest(a) x)
                                  from (select {expr} as a) z""").fetchone()
        def ranked(data, cutoff="'2000-01-01'"):
            values = ','.join('null::pg_temp.rank_item' if x is None else row(*x) for x in data)
            return rows(f"pg_temp.ranked(array[{values}], {cutoff})")
        stamp = "2020-01-01"
        sample = [(2, stamp, -2), (1, 'infinity', 3), (4, stamp, 0), (7, '1999-12-31', 1)]
        assert ranked(sample) == (1, [4, 2, 1])
        assert ranked(sample, "null") == (None, [])
        assert ranked([(None, stamp, 0), (-5, stamp, 2)]) == (None, [])
        assert ranked([None, (3, None, 2), (9, stamp, 7)]) == (1, [9])
        assert ranked([(1, stamp, 1), (2, stamp, None)]) == (1, [2, 1])
        assert sorted(ranked([(1, stamp, 1), (2, stamp, 1)])[1]) == [1, 2]
        assert rows('pg_temp.ranked_shift()') == (1, [3, 2, 1])
        bounds = [-9223372036854775808, 0, 9223372036854775807]
        vals = ','.join(row(v, stamp, 1) for v in bounds)
        assert rows(f'pg_temp.ranked_all(array[{vals}])') == (1, bounds[::-1])
        db.execute("savepoint invalid_input")
        try:
            rows(f"pg_temp.ranked_throw(array[{row(1, stamp, 1)},{row(2, stamp, 0)}])")
        except psycopg.Error as exc:
            assert exc.sqlstate == '22012', exc.sqlstate
            db.execute("rollback to savepoint invalid_input")
        else:
            raise AssertionError("division by zero was skipped")
        assert ranked(sample) == (1, [4, 2, 1])
        print("SPI composite boundary tests passed")
    finally:
        db.execute("rollback")

if __name__ == '__main__':
    with psycopg.connect(autocommit=True) as db:
        check(db)
