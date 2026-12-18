"""Automatic, generic and custom SPI cursors, including a non-eligible projection."""
import json
import psycopg

def check(db):
    db.execute("begin")
    try:
        db.execute("set local plan_cache_mode = auto")
        db.execute("set local time zone 'UTC'")
        db.execute("""create function pg_temp.collect_rows(j jsonb)
            returns text language plpgsql stable as $$
            declare r record; s text := '';
            begin
                for r in
                    select x.id, x.id as id_copy
                      from jsonb_to_recordset(j) as x(id int, k int, v bigint, stamp timestamptz)
                     order by x.stamp desc nulls first,
                              case when x.v > 0 then 0 else 1 end,
                              x.k asc nulls last
                loop
                    if r.id is distinct from r.id_copy then raise exception 'bad projection'; end if;
                    s := s || r.id::text || ',';
                end loop;
                if not found then return '-'; end if;
                return s;
            end $$""")
        db.execute("""create function pg_temp.project_division(j jsonb, den int)
            returns integer language plpgsql stable as $$
            declare r record; s int := 0;
            begin
                for r in
                    select 10 / den as projected
                    from jsonb_to_recordset(j) as x(id int)
                    order by x.id
                loop s := s + r.projected; end loop;
                return s;
            end $$""")
        def division(values, den, expected):
            db.execute("savepoint before_div")
            try:
                got = db.execute("select pg_temp.project_division(%s::jsonb,%s::int)",
                                 (json.dumps(values), den),prepare=True).fetchone()[0]
            except psycopg.Error as exc:
                assert expected is None and exc.sqlstate == '22012', (expected, exc.sqlstate)
                db.execute("rollback to savepoint before_div")
            else:
                assert got == expected, (got, expected)
            db.execute("release savepoint before_div")
        def call(values, fn='collect_rows'):
            arg = json.dumps(values) if values is not None else None
            return db.execute('select pg_temp.' + fn + '(%s::jsonb)', (arg,), prepare=True).fetchone()[0]
        rows = [
            dict(id=1, stamp='-infinity', k=-1, v=5),
            dict(id=2, stamp='infinity', k=2147483647, v=1),
            dict(id=3, k=2147483647, v=0),
            dict(id=4, k=-2147483648, v=0),
            dict(id=5, k=None, v=1),
            dict(id=6, stamp='infinity', k=-2147483648, v=2),
            dict(id=7, stamp='2020-01-01 00:00+00', k=0, v=0),
        ]
        for mode in ("auto", "force_generic_plan", "force_custom_plan"):
            db.execute("set local plan_cache_mode = " + mode)
            for _ in range(9 if mode == "auto" else 1):
                for n,want in [(0,"-"), (1,"1,"), (3,"3,2,1,"), (4,"4,3,2,1,"),
                               (6,"5,4,3,6,2,1,"), (7,"5,4,3,6,2,7,1,")]:
                    assert call(rows[:n]) == want
            # The non-eligible projection is evaluated while planning a
            # custom plan, but only on live rows in the generic plan.
            division([], 0, 0 if mode == "force_generic_plan" else None)
            division(rows[:1], 0, None)
            division(rows[:3], 2, 15)
        assert call(rows[:2]) == "2,1,"
        print("SPI forward cursor plan modes passed")
    finally:
        db.execute("rollback")

if __name__ == '__main__':
    with psycopg.connect(autocommit=True) as db:
        check(db)
