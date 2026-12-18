"""Date range filters retain UTC and local midnight, NULL and infinity semantics."""
import psycopg


def check(db):
    db.execute("begin")
    db.execute("set local statement_timeout='4s'")
    db.execute("set local timezone='UTC'")
    db.execute("create temporary table moments (k int, t timestamptz, alt timestamptz, naive timestamp)")
    db.execute("""
        insert into moments
        select i, case when i%2=0 then v end, v, v at time zone 'UTC'
        from (values (1, '-infinity'::timestamptz),
            (2, 'infinity'), (3, null), (4, '1960-02-28 23:59:59.999999+00'),
            (5, '1960-02-29 00:00+00'), (6, '1960-03-01 00:00+00'),
            (7, '2024-03-10 04:59:59.999999+00'), (8, '2024-03-10 05:00+00'),
            (9, '2024-03-11 03:59:59.999999+00'), (10, '2024-03-11 04:00+00'),
            (11, '2011-12-30 09:59:59.999999+00'), (12, '2011-12-30 10:00+00'),
            (13, '2024-10-26 21:00+00'), (14, '2024-03-10 00:00+00')) as src(i,v)
    """)
    db.execute("analyze moments")
    for policy in ('force_custom_plan', 'force_generic_plan'):
        db.execute("set local plan_cache_mode="+policy)
        db.execute("""
            prepare bounded(date) as select k from moments
            where coalesce(t,alt)::date >= $1 and $1 >= coalesce(t,alt)::date order by k
        """)
        for zone, boundary, expected in (
            ('UTC', '1960-02-29', [5]),
            ('Etc/GMT+5', '2024-03-10', [8,9,10]),
            ('Etc/GMT-3', '2024-10-27', [13]),
            ('UTC','2024-03-10',[7,8,14]),
            ('America/New_York','2024-03-10',[8,9]),
            ('Pacific/Apia','2011-12-30',[]),
            ('UTC','infinity',[2]),
            ('UTC','-infinity',[1]),
        ):
            db.execute(f"set local timezone='{zone}'")
            got = db.execute(f"execute bounded('{boundary}')").fetchall()
            assert [k for k, in got] == expected, (zone, boundary, got)
        assert not db.execute("execute bounded(null)").fetchall()
        db.execute("deallocate bounded")
    sql = """select k from moments where naive::date > date '1960-02-28'
        and naive::date < date '1960-03-01' order by k"""
    assert db.execute(sql).fetchall() == [(5,)]
    # The other normalization rules may already have rewritten a bound.
    mixed = """select k from moments
        where naive::date >= timestamp '1960-02-28 12:00'
          and coalesce(naive::date, date 'infinity') < date '1960-03-01'"""
    assert db.execute(mixed).fetchall() == [(5,)]
    assert db.execute("select count(*) from moments where t::date <= date '400000-01-01'").fetchone() == (6,)
    db.execute("rollback")


def changing_zone(db):
    db.execute("begin")
    db.execute("set local statement_timeout='4s'")
    db.execute("set local timezone='UTC'")
    db.execute("create temporary table instants (k int, t timestamptz)")
    db.execute("""
        insert into instants values
            (7, '2024-03-10 04:59:59.999999+00'), (8, '2024-03-10 05:00+00'),
            (9, '2024-03-11 03:59:59.999999+00'), (10, '2024-03-11 04:00+00'),
            (14, '2024-03-10 00:00+00')
    """)
    db.execute("analyze instants")
    utc = [7, 8, 14]
    fixed = [8, 9, 10]
    pred = "t::date >= date '2024-03-10' and t::date <= date '2024-03-10'"
    sql = "select k from instants where " + pred

    def ids(query):
        return [r[0] for r in db.execute(query).fetchall()]

    # A warm statement in one fixed zone must not retain its bound in another.
    db.execute("prepare day_scan as " + sql)
    for zone, expected in [("UTC", utc), ("Etc/GMT+5", fixed), ("America/New_York", [8, 9]), ("UTC", utc)]:
        db.execute(f"set local timezone='{zone}'")
        assert ids("execute day_scan") == expected
    db.execute("deallocate day_scan")
    for zone, day, expected in [
        ("UTC", "2024-03-10", utc), ("Etc/GMT+5", "2024-03-10", fixed),
        ("Etc/GMT+5", "2024-03-11", []), ("America/New_York", "2024-03-10", [8, 9]),
        ("UTC", "2024-03-11", [9, 10]), ("UTC", None, []), ("UTC", "2024-03-10", utc),
    ]:
        db.execute(f"set local timezone='{zone}'")
        rows = db.execute("select k from instants where t::date >= %s::date and %s::date >= t::date order by k",
                          (day, day), prepare=False)
        assert [k for k, in rows.fetchall()] == expected

    # The single-page heap must stay streaming across fetches and between
    # a volatile projection on the first row and the next row's filter.
    db.execute("declare days no scroll cursor for " + sql)
    assert ids("fetch 1 from days") == [7]
    db.execute("set local timezone='Etc/GMT+5'")
    assert ids("fetch all from days") == fixed
    db.execute("close days")
    db.execute("set local timezone='UTC'")
    assert ids("select k, set_config('timezone','Etc/GMT+5',true) from instants where " + pred) == [7] + fixed
    db.execute("set local timezone='UTC'")
    assert ids("select k from instants where (select set_config('timezone','Etc/GMT+5',true)) is not null and " + pred) == fixed
    db.execute("rollback")


if __name__ == '__main__':
    with psycopg.connect(autocommit=True) as db:
        check(db)
        changing_zone(db)
    print("Calendar range checks passed")
