"""Fixed-duration timestamp shifts and the calendar fallback."""
import psycopg


def check(db):
    db.execute("begin")
    db.execute("set local timezone='UTC'")
    db.execute("create temp table page_clock(id int, wall timestamp, instant timestamptz)")
    db.execute("""
        insert into page_clock values
        (1, '1999-12-31 23:59:59.999999', '1999-12-31 23:59:59.999999+00'),
        (2, '2000-02-29 12:30', '2000-02-29 12:30+00'),
        (3, '2021-03-13 12:00', '2021-03-13 12:00-05'),
        (4, '2021-11-06 12:00', '2021-11-06 12:00-04'),
        (5, '-infinity', '-infinity'), (6, 'infinity', 'infinity'), (7, null, null),
        (8, '0001-12-31 23:59:59 BC', '0001-12-31 23:59:59 BC')
    """)
    db.execute("create temp table page_span(id int, delta interval)")
    spans = ("1 microsecond", "-03:14:15.926535", "0 hours", "24 hours", "1 day", "1 month")
    for i, span in enumerate(spans):
        db.execute(f"insert into page_span values ({i}, interval '{span}')")
    for zone in ("UTC", "America/New_York"):
        db.execute("set local timezone='" + zone + "'")
        for i, span in enumerate(spans):
            # The reference reads an actual interval column, so it cannot
            # take the specialized constant-duration path.
            q = """select id, (wall + delta)::text, (wall - delta)::text,
                       (instant + delta)::text, (instant - delta)::text,
                       date_part('hour', instant + delta)
                   from page_clock"""
            ref = q.replace("select id", "select page_clock.id")
            ref += f" cross join page_span s where s.id={i} order by page_clock.id"
            actual = db.execute(q.replace("delta", f"interval '{span}'") + " order by id").fetchall()
            assert actual == db.execute(ref).fetchall(), (zone, span)
            assert actual[6][1:] == (None,) * 5
            if zone == "America/New_York" and span in ("1 day", "24 hours"):
                assert actual[2][-1] == (12 if span == "1 day" else 13)

    # Successive bindings may select different shifts or a calendar
    # interval. Reusing compiled code must not reuse a previous offset.
    for mode in ("force_custom_plan", "force_generic_plan"):
        db.execute("set local plan_cache_mode=" + mode)
        sql = "select date_part('hour', instant + %s::interval) from page_clock where id=3"
        for span, hour in (("24 hours", 13), ("1 day", 12), ("-1 hour", 11), ("24 hours", 13)):
            assert db.execute(sql, (span,), prepare=True).fetchone() == (hour,)

    db.execute("set local timezone='UTC'")
    db.execute("""
        insert into page_clock values
        (9, '294276-12-31 23:59:59.999999', '294276-12-31 23:59:59.999999+00'),
        (10, '4714-11-24 00:00:00 BC', '4714-11-24 00:00:00 BC')
    """)
    for col in ("wall", "instant"):
        for i, op, span in (
            (9, "+", "1 microsecond"), (9, "+", "256 hours"),
            (10, "-", "1 microsecond"), (10, "+", "-1 microsecond"),
            (6, "-", "infinity"), (5, "+", "infinity"),
        ):
            db.execute("savepoint out_of_range")
            try:
                db.execute(f"select ({col} {op} interval '{span}')::text from page_clock where id={i}").fetchall()
            except psycopg.errors.DatetimeFieldOverflow:
                db.execute("rollback to out_of_range")
            else:
                raise AssertionError((col, i, op, span))
        db.execute("savepoint prior_error")
        try:
            db.execute(f"""
                select (({col} + (1/(id-9)) * interval '1 microsecond') + interval '256 hours')::text
                from page_clock where id=9
            """).fetchall()
        except psycopg.errors.DivisionByZero:
            db.execute("rollback to prior_error")
        else:
            raise AssertionError("the timestamp operand must raise first")
        assert db.execute(f"""
            select (case when id=9 then null else {col} + interval '1 microsecond' end)::text
            from page_clock where id=9
        """).fetchone() == (None,)
    db.execute("rollback")


if __name__ == "__main__":
    with psycopg.connect(autocommit=True) as db:
        check(db)
