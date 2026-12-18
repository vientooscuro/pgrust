"""Preserve index-qual semantics when checking a time range before projection."""
import psycopg


def check(db):
    db.execute("begin")
    db.execute("set local timezone='UTC'")
    db.execute("set local enable_bitmapscan=off")
    db.execute("set local enable_seqscan=off")
    db.execute("create temporary table range_rows (k integer, moment timestamptz, id integer, payload text)")
    db.execute("""
        insert into range_rows
        select i%32, case when i%19<>0 then timestamptz '2022-01-01 00:00+00'+ i * interval '2 hours' end,
               i, repeat('x', i%150)
        from generate_series(1,16000) s(i)
    """)
    db.execute("""
        insert into range_rows values
        (3, '-infinity', -1, null), (3, 'infinity', -2, null),
        (3, '2024-01-01 00:00:00+00', -3, null),
        (3, '2024-01-01 05:00:00+00', -4, null),
        (3, '2024-02-01 00:00:00+00', -5, null),
        (3, '2024-02-01 04:59:59.999999+00', -6, null)
    """)
    db.execute("create index on range_rows(k)")
    db.execute("analyze range_rows")
    query = """select id, payload from range_rows where k=3 and moment is not null
               and date_part('year', moment + interval '3 hours')=%s::float8
               and date_part('month', moment + interval '3 hours')=%s::float8 order by id"""
    ref = """select id, payload from range_rows where k=3 and
             date_trunc('month', moment + interval '3 hours')=make_date(%s::int,%s::int,1)::timestamptz order by id"""
    for mode in ("force_custom_plan","force_generic_plan"):
        db.execute("set local plan_cache_mode=" + mode)
        for zone in ("UTC", "America/New_York", "Pacific/Kiritimati"):
            db.execute("set local timezone='" + zone + "'")
            for args in ((2022,2),(2024,1),(2027,1),(2024,1)):
                got = db.execute(query, args, prepare=True).fetchall()
                expected = db.execute(ref, args, prepare=True).fetchall()
                assert got == expected, (zone, args)
        assert db.execute(query, (2024.5,1), prepare=True).fetchall() == []
    sql = query.replace("%s::float8","2024::float8",1).replace("%s::float8","1::float8")
    # The pre-check is below the original quals. It cannot drop a row on
    # which an earlier expression would have been visible.
    db.execute("create temporary sequence range_seen")
    db.execute(sql.replace("k=3 and", "k=3 and nextval('range_seen')>0 and")).fetchall()
    assert db.execute("select currval('range_seen')").fetchone()[0] > 400
    db.execute("insert into range_rows values (3,'294276-12-31 23:59:59+00', -7, null)")
    db.execute("savepoint out_of_range")
    try:
        db.execute(sql).fetchall()
    except psycopg.errors.DatetimeFieldOverflow:
        db.execute("rollback to out_of_range")
    else:
        raise AssertionError("the original qualifying expression must report overflow")
    db.execute("rollback")


if __name__ == "__main__":
    with psycopg.connect(autocommit=True) as db:
        check(db)
