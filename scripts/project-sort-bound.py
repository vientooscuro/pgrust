"""Check an early sort bound on an in-memory scan with a computed second key."""
import psycopg


def check(db):
    db.execute("set local statement_timeout = '12s'")
    db.execute("set local work_mem = '8MB'")
    db.execute("create temp table prefix_sample(i int, flag boolean, score int, a text, b text)")
    db.execute("""
        insert into prefix_sample
        select i, case when i%173 <> 0 then i%11 = 0 end,
               case when i%19 <> 0 then i%113 - 60 end,
               case when i%2 <> 0 then (i%37)::text end, (i%17)::text
        from generate_series(1, 6350) as i
    """)
    db.execute("analyze prefix_sample")
    source = db.execute("select i, flag, score, a, b from prefix_sample").fetchall()
    for pos, expr, desc, first in [
        (1, "flag", True, True),
        (1, "flag", False, False),
        (2, "score", False, True),
        (2, "score", True, False),
    ]:
        sql = f"""select i from prefix_sample where i > 0
            order by {expr} {'desc' if desc else 'asc'} nulls {'first' if first else 'last'},
                     (coalesce(a, '') || case when a is null then b else '-' || b end) collate "C", i
            limit 17 offset 2"""
        def key(row):
            i, _, _, a, b = row
            v = row[pos]
            return ((v is None) != first, (-v if desc else v) if v is not None else 0,
                    b if a is None else a + '-' + b, i)
        expected = [r[0] for r in sorted(source, key=key)[2:19]]
        assert [r[0] for r in db.execute(sql)] == expected, expr

    # All winning rows arrive after the first cut. A boolean carried
    # in a machine word must order identically before and after projection.
    db.execute("create temp table late(i int not null, a text, b text, f boolean not null, g boolean, j int not null, h bigint not null)")
    db.execute("""insert into late
        select i, lpad((12000-i)::text, 5, '0'), null, i>11900, i>11900, (i>11900)::int, (i>11900)::int
        from generate_series(1, 12000) i""")
    db.execute("analyze late")
    for col in ("f", "g", "j", "h"):
        sql = f"""select i, a, b, f, g from late where i > 0
            order by {col} desc, (coalesce(a, '') || case when a is null then b else coalesce(' ' || b, '') end) collate "C"
            limit 50"""
        assert [r[0] for r in db.execute(sql, prepare=True)] == list(range(12000, 11950, -1)), col

    # A rejected row must still observe the original expression's effects.
    db.execute("create temporary sequence prefix_calls")
    db.execute("""select i from prefix_sample
        order by flag desc nulls first, nextval('prefix_calls') limit 10""").fetchall()
    assert db.execute("select last_value from prefix_calls").fetchone()[0] == len(source)
    try:
        db.execute("""select i from prefix_sample
            order by flag desc nulls first, 1 / (6350 - i) limit 10""").fetchall()
    except psycopg.errors.DivisionByZero:
        db.rollback()
    else:
        raise AssertionError("suppressed a division by zero on the last row")


if __name__ == "__main__":
    with psycopg.connect() as conn:
        check(conn)
