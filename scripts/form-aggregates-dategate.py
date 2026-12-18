"""Early rejection through coalesce must preserve validity, tail and missing values."""
import psycopg


def check(db):
    db.execute("begin")
    db.execute("set local statement_timeout='4s'")
    db.execute("set local timezone='UTC'")
    db.execute("""
        create temporary table moments(
            id integer, flag boolean not null, pre text, legacy text,
            fallback timestamptz, a text, b text, c text, d text, e text, f text,
            g text, keep boolean, body text, extra text)
    """)
    db.execute("""
        insert into moments select 0, false, null, 'old', '1999-01-01', null, null,
          'a', 'b', null, null, 'c', null, 'before', null
    """)
    db.execute("alter table moments drop column legacy")
    db.execute("alter table moments add column preferred timestamptz default '2000-01-02 00:00+00'")
    db.execute("""
        insert into moments
        select i, i%7=0, case when i%2=1 then 'x' end,
               case when i%11<>0 then timestamptz '2000-01-01' + (i%4) * interval '1 day' end,
               'a', case when i%3=0 then repeat('x', 10000) end, 'b',
               case when i%5=0 then '' end, 'c', 'd', 'e', case when i%8<>1 then i%13=0 end,
               case when i%6<>0 then repeat('y',i%17) end, 'tail',
               case when i%5=0 then timestamptz '2000-01-01' + (3-i%4) * interval '1 day' end
          from generate_series(1,384) g(i)
    """)
    db.execute("analyze moments")
    def expected(day):
        rows = [(0, "before")] if day == 2 else []
        for i in range(1, 385):
            date = 4-i%4 if i%5==0 else 1+i%4 if i%11 else None
            if date == day and i%7 and (i%8==1 or i%13):
                rows.append((i, "y"*(i%17) if i%6 else None))
        return rows
    db.execute("set local plan_cache_mode=force_custom_plan")
    db.execute("""
        prepare by_day(date) as select id, body from moments
          where not flag and not coalesce(keep,false)
          and coalesce(preferred,fallback)::date >= $1
          and coalesce(preferred,fallback)::date <= $1 order by id
    """)
    for day in (2, 1, 4, 5, 3, 2):
        rows = db.execute(f"execute by_day('2000-01-0{day}')").fetchall()
        assert rows == expected(day), (day, len(rows), len(expected(day)))
    assert not db.execute("execute by_day(null)").fetchall()
    db.execute("deallocate by_day")
    # The clean copy has full tuples. A repeated bind changes the bound,
    # and a non-NULL preferred value can override a rejected fallback.
    db.execute("create temporary table full_rows as select * from moments")
    db.execute("analyze full_rows")
    for policy in ("force_custom_plan", "force_generic_plan"):
        db.execute("set local plan_cache_mode=" + policy)
        db.execute("""
            prepare span(timestamptz, timestamptz) as select id, body from full_rows
              where not flag and not coalesce(keep, false) and body is not null
              and coalesce(preferred, fallback) >= $1
              and coalesce(preferred, fallback) < $2 order by id
        """)
        for day in (1, 4, 2, 5):
            sql = f"execute span('2000-01-0{day}', '2000-01-0{day + 1}')"
            assert db.execute(sql).fetchall() == [x for x in expected(day) if x[1] is not None]
        db.execute("deallocate span")
    # An arithmetic condition prevents speculative rejection.
    db.execute("savepoint raised")
    try:
        db.execute("""
            select id from moments where 1 / (id-id) = 0
              and coalesce(preferred,fallback) >= timestamptz '2000-01-02'
        """).fetchall()
        raise AssertionError("skipped arithmetic error")
    except psycopg.errors.DivisionByZero:
        db.execute("rollback to savepoint raised")
    # Both an all-present tuple and a nullable tuple can carry the preferred
    # timestamp; neither may be rejected solely from the fallback bound.
    db.execute("""
        create temporary table dense(
            id int, fallback timestamp, a text, b text, c text,
            d text, e text, f text, body text, preferred timestamp)
    """)
    db.execute("""
        insert into dense select i, t, '', 'a', repeat('b',400), 'd', 'e', 'f', txt, p
        from (values (1, timestamp '-infinity', 'a', timestamp '1950-01-01'),
                     (2, 'infinity', 'b', null), (3, null, 'c', null),
                     (4, '1960-01-01', null, null), (5, null, 'e', '1970-12-31'),
                     (6, '1960-01-01', 'f', 'infinity'),
                     (7, '1949-12-31 23:59:59.999999', 'g', null),
                     (8, '2000-01-01', 'h', null)) q(i,t,txt,p)
    """)
    rows = db.execute("""
        select id, body from dense
        where coalesce(preferred,fallback) >= timestamp '1950-01-01'
          and coalesce(preferred,fallback) < timestamp '2000-01-01' order by id
    """).fetchall()
    assert rows == [(1, "a"), (4, None), (5, "e")]
    rows = db.execute("""
        select id from dense
        where coalesce(preferred,fallback) <= timestamp '1950-01-01' order by id
    """).fetchall()
    assert rows == [(1,), (7,)]
    db.execute("rollback")


if __name__ == "__main__":
    with psycopg.connect(autocommit=True) as db:
        check(db)
    print("coalesce heap checks passed")
