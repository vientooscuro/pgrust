"""Exercise small forward SPI cursor results, projections and error boundaries."""
import json
import psycopg

def check(db):
    db.execute("begin")
    try:
        db.execute("set local plan_cache_mode = force_generic_plan")
        db.execute("set local datestyle = 'ISO, YMD'")
        db.execute("set local time zone 'UTC'")
        db.execute("""create function pg_temp.read_records(j jsonb)
                returns text language plpgsql stable as $$
                declare r record; s text := '';
                begin
                    for r in select x.v, x.k, x.stamp, x.v as twice
                             from jsonb_to_recordset(j) as x(k int, stamp timestamptz, v bigint)
                             order by x.stamp, case when x.v > 0 then 0 else 1 end, x.k
                    loop
                        s := s || coalesce(r.v::text, '-') || ',' ||
                             coalesce(r.k::text, '-') || ',' ||
                             coalesce(extract(epoch from r.stamp)::bigint::text, '-') || ',' ||
                             coalesce(r.twice::text, '-') || '|';
                    end loop;
                    if not found then
                        if r.v is not null then raise exception 'unexpected stale row'; end if;
                        return 'empty';
                    end if;
                    return s;
                end $$""")
        db.execute("""create function pg_temp.read_one(j jsonb)
                returns bigint language plpgsql stable as $$
                declare c refcursor; r record; v bigint;
                begin
                    open c no scroll for select x.v from jsonb_to_recordset(j) as x(v bigint) order by x.v;
                    fetch c into r;
                    v := r.v;
                    fetch c into r;
                    if found then raise exception 'unexpected second row'; end if;
                    close c;
                    return v;
                end $$""")
        db.execute("""create function pg_temp.read_throw(j jsonb)
                returns integer language plpgsql stable as $$
                declare r record;
                begin
                    for r in select 1 / x.k as v from jsonb_to_recordset(j) as x(k int) order by x.k
                    loop return r.v; end loop;
                    return null;
                end $$""")
        def read(value, fn='read_records'):
            arg = None if value is None else json.dumps(value)
            return db.execute('select pg_temp.' + fn + '(%s::jsonb)', (arg,), prepare=True).fetchone()[0]
        for value, expected in [
            (None, 'empty'), ([], 'empty'), ([{}], '-,-,-,-|'),
            ([{'v': 0, 'k': -7}], '0,-7,-,0|'),
            ([{'v': 9223372036854775807, 'k': 3}], '9223372036854775807,3,-,9223372036854775807|'),
            ([{'v': None, 'k': 1}], '-,1,-,-|'),
            ([{'v': -1, 'k': 1}, {'v': 2, 'k': 2}], '2,2,-,2|-1,1,-,-1|'),
            ([{'v': 1, 'k': 8}, {'v': 2, 'k': 4}], '2,4,-,2|1,8,-,1|'),
            ([], 'empty'),
        ]:
            result = read(value)
            assert result == expected, (result, expected)
        assert read([{'v': 21}], 'read_one') == 21
        assert read([], 'read_one') is None
        sample = [{'v': 5, 'stamp': '1970-01-01 00:00:00'}]
        assert read(sample) == '5,-,0,5|'
        db.execute("set local time zone 'Asia/Tokyo'")
        assert read(sample) == '5,-,-32400,5|'
        for fn, value, states in [
            ('read_records', [0], {'22023'}),
            ('read_records', {}, {'22023'}),
            ('read_records', [{'k': 2147483648}], {'22003'}),
            ('read_records', [{'v': 'invalid'}], {'22P02'}),
            ('read_records', [{'stamp': 'bad-timestamp'}], {'22007', '22008'}),
            ('read_throw', [{'k': 0}], {'22012'}),
        ]:
            db.execute('savepoint invalid_record')
            try:
                read(value, fn)
            except psycopg.Error as exc:
                assert exc.sqlstate in states, (exc.sqlstate, states)
                db.execute('rollback to savepoint invalid_record')
            else:
                raise AssertionError('invalid record accepted')
            db.execute('release savepoint invalid_record')
        assert read([{'v': -1}]) == '-1,-,-,-1|'
        print("SPI singleton recordset passed")
    finally:
        db.execute("rollback")

if __name__ == '__main__':
    with psycopg.connect(autocommit=True) as db:
        check(db)
