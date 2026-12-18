"""Keep local calendar dates correct across plan reuse and session zone changes."""
import psycopg


def check(db):
    db.execute("begin")
    db.execute("set local statement_timeout = '4s'")
    db.execute("set local datestyle = 'ISO, MDY'")
    db.execute("set local timezone = 'UTC'")
    db.execute("set local plan_cache_mode = force_generic_plan")
    db.execute("""
        prepare calendar(timestamptz, timestamp) as
        select $1::date::text, $2::date::text
    """)
    assert db.execute("execute calendar(null, null)").fetchone() == (None, None)
    assert db.execute("execute calendar('-infinity', 'infinity')").fetchone() == ("-infinity", "infinity")
    assert db.execute("execute calendar('infinity', '-infinity')").fetchone() == ("infinity", "-infinity")

    # Same prepared casts before and after a zone change. Every input is UTC.
    def expect(instant, day):
        local = instant.split(" ")[0]
        assert db.execute(f"execute calendar('{instant}+00', '{instant}')").fetchone() == (day, local)

    for value in ("1999-12-31 23:59:59.999999", "2000-01-01 00:00:00", "1960-02-29 01:00:00"):
        expect(value, value.split(" ")[0])
    db.execute("set local timezone = 'Etc/GMT+5'")
    expect("2000-01-01 04:59:59.999999", "1999-12-31")
    expect("2000-01-01 05:00:00", "2000-01-01")
    db.execute("set local timezone = 'Etc/GMT-8'")
    expect("1960-02-29 16:00:00", "1960-03-01")
    db.execute("set local timezone = 'Europe/Moscow'")
    expect("2010-06-01 20:00:00", "2010-06-02")
    expect("2016-06-01 20:00:00", "2016-06-01")
    db.execute("set local timezone = 'America/New_York'")
    expect("2024-03-10 04:59:59.999999", "2024-03-09")
    expect("2024-03-11 04:00:00", "2024-03-11")
    db.execute("set local timezone = 'Pacific/Apia'")
    expect("2011-12-30 09:59:59.999999", "2011-12-29")
    expect("2011-12-30 10:00:00", "2011-12-31")
    db.execute("rollback")


if __name__ == "__main__":
    with psycopg.connect(autocommit=True) as db:
        check(db)
    print("Calendar day checks passed")
