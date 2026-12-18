"""Saved SPI expressions and forward-only cursors. All objects are transient."""
import json

import psycopg


def check(db):
    def one(query, args=()):
        return db.execute(query, args, prepare=True).fetchone()[0]

    def fails(query, states, args=()):
        db.execute("savepoint before_error")
        try:
            one(query, args)
        except psycopg.Error as exc:
            assert exc.sqlstate in states, (exc.sqlstate, states)
            db.execute("rollback to savepoint before_error")
        else:
            raise AssertionError("missing expected SQL error")
        db.execute("release savepoint before_error")

    db.execute("begin")
    try:
        db.execute("set local plan_cache_mode = auto")
        db.execute("set local time zone 'UTC'")
        db.execute("create temporary table spi_entry(v bigint, k int)")
        db.execute("create temporary sequence spi_marks")
        db.execute("""create function pg_temp.spi_move(a pg_temp.spi_entry[], wanted int, depth int)
            returns text language plpgsql as $$
            declare old pg_temp.spi_entry[]; r pg_temp.spi_entry[]; s numeric; nested text := '';
            begin
                r := array(select x from unnest(a) x where x.k >= wanted order by x.k desc);
                old := r;
                s := coalesce((select sum(x.v) from unnest(r) x), 12345678901234567890.125);
                r := array(select x from unnest(r) x where x.v < 0 order by x.k);
                if depth > 0 then
                    nested := ':' || pg_temp.spi_move(a, wanted + 1, depth - 1);
                end if;
                return cardinality(old)::text || ',' || s::text || ',' || cardinality(r)::text || nested;
            end $$""")
        db.execute("""create function pg_temp.spi_default(a pg_temp.spi_entry[], n int)
            returns numeric language plpgsql as $$
            begin
                return coalesce((select sum(x.v) from unnest(a) x), 5/n);
            end $$""")
        db.execute("""create function pg_temp.spi_ids(j jsonb)
            returns text language plpgsql stable as $$
            declare r record; s text := '';
            begin
                for r in select x.id, x.id as id_copy
                           from jsonb_to_recordset(j) x(id int, k int, v bigint, stamp timestamptz)
                          order by x.stamp desc nulls first,
                                   case when x.v > 0 then 0 else 1 end, x.k asc nulls last
                loop
                    if r.id is distinct from r.id_copy then raise exception 'bad projection'; end if;
                    s := s || r.id::text;
                end loop;
                if not found then return '-'; end if;
                return s;
            end $$""")
        db.execute("""create function pg_temp.spi_slow(j jsonb, den int)
            returns bigint language plpgsql volatile as $$
            declare r record; s bigint := 0;
            begin
                for r in select 10 / den as v, nextval('pg_temp.spi_marks') as n
                          from jsonb_to_recordset(j) x(id int) order by x.id
                loop s := s + r.v + r.n; end loop;
                return s;
            end $$""")
        db.execute("""create function pg_temp.spi_fetch(j jsonb)
            returns text language plpgsql stable as $$
            declare c refcursor; r record; s text := '';
            begin
                open c no scroll for select x.id from jsonb_to_recordset(j) x(id int, v bigint)
                                     order by x.v desc nulls last;
                loop
                    fetch next from c into r;
                    exit when not found;
                    s := s || r.id::text;
                end loop;
                close c;
                return s;
            end $$""")
        values = "array[row(7,1)::pg_temp.spi_entry,row(-1,2)::pg_temp.spi_entry]"
        move = f"select pg_temp.spi_move({values},%s::int,%s::int)"
        inactive = '0,12345678901234567890.125,0'
        assert one(move, (1, 2)) == '2,6,1:1,-1,1:' + inactive
        assert one(move, (None, 0)) == inactive
        null_move = "select pg_temp.spi_move(null,1,0)"
        assert one(null_move) == inactive
        ids = "select pg_temp.spi_ids(%s::jsonb)"
        rows = [
            dict(id=1, stamp='-infinity', k=-1, v=5),
            dict(id=2, stamp='infinity', k=2147483647, v=1),
            dict(id=3, k=2147483647, v=0),
            dict(id=4, k=-2147483648, v=0),
            dict(id=5, k=None, v=1),
            dict(id=6, stamp='infinity', k=-2147483648, v=2),
            dict(id=7, stamp='2020-01-01 00:00+00', k=0, v=0),
        ]
        assert one(ids, (json.dumps(rows[:3]),)) == '321'
        db.execute("savepoint before_shape")
        db.execute("alter table pg_temp.spi_entry add column extra int")
        assert one(null_move) == inactive
        db.execute("savepoint before_rename")
        db.execute("alter table pg_temp.spi_entry rename column k to other")
        # A cached unnest field may continue to use its attnum after a rename.
        # Force name resolution before checking the missing-column error.
        db.execute("discard plans")
        fails(null_move, {'42703'})
        db.execute("rollback to savepoint before_rename")
        assert one(null_move) == inactive
        db.execute("rollback to savepoint before_shape")
        db.execute("discard plans")
        assert one(move, (1, 0)) == '2,6,1'
        assert one(ids, (json.dumps(rows[:3]),)) == '321'
        for mode in ("auto", "force_generic_plan", "force_custom_plan"):
            db.execute("set local plan_cache_mode = " + mode)
            for n, want in enumerate(('-', '1', '21', '321', '4321', '54321', '543621', '5436271')):
                assert one(ids, (json.dumps(rows[:n]),)) == want
            # Only a generic plan defers the failing fallback until the aggregate returns null.
            full = f"select pg_temp.spi_default({values},0)"
            if mode == "force_generic_plan":
                assert one(full) == 6
            else:
                fails(full, {'22012'})
            fails("select pg_temp.spi_default('{}'::pg_temp.spi_entry[],0)", {'22012'})
            assert one(move, (2, 0)) == '1,-1,1'
        db.execute("set local plan_cache_mode = auto")
        ties = [dict(id=n) for n in (6, 2, 4, 1, 5, 3)]
        assert one(ids, (json.dumps(ties),)) == '624153'
        assert one(ids, (None,)) == '-'
        big = [dict(id=i+1, v=v) for i, v in enumerate((-9223372036854775808, None, 9223372036854775807, -2, 1, 0))]
        assert one("select pg_temp.spi_fetch(%s::jsonb)", (json.dumps(big),)) == '356412'
        assert one("select pg_temp.spi_slow(%s::jsonb,2)", (json.dumps(rows[:3]),)) == 21
        assert one("select currval('pg_temp.spi_marks')") == 3
        for last, states in [(0, {'22023'}), ({'id': 2147483648}, {'22003'}),
                             ({'k': 'bad'}, {'22P02'}), ({'stamp': 'bad'}, {'22007', '22008'})]:
            fails(ids, states, (json.dumps(rows[:4] + [last]),))
        assert one(ids, (json.dumps(rows[:2]),)) == '21'
        print("saved SPI arrays and forward cursors passed")
    finally:
        db.execute("rollback")


if __name__ == "__main__":
    with psycopg.connect(autocommit=True) as db:
        check(db)
