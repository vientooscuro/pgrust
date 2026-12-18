"""A top bound may skip decoding later heap fields only for quiet rows."""
import psycopg


def check(db):
    db.execute("set local statement_timeout = '15s'")
    db.execute("set local work_mem = '8MB'")
    db.execute("""create temp table wide_hits (
            i int, flag bool, stamp int, n text, a text, b text, c text,
            d text, e text, f text, g text, h text collate "C")""")
    db.execute("""insert into wide_hits
        select i, case when i % 499 <> 0 then i > 12000 end,
            case when i % 373 <> 0 then -i end, null, '', null,
            repeat('x', i % 41), '', null, null, 'p', lpad((12120-i)::text, 5, '0')
        from generate_series(1, 12120) i""")
    db.execute("analyze wide_hits")
    source = db.execute("select i, flag, stamp, g, h from wide_hits").fetchall()
    for idx, expr, desc, first in [(1, "flag", True, False), (1, "flag", True, True),
                                   (1, "flag", False, True), (2, "stamp", False, False)]:
        sql = f"""select i, g, h from wide_hits where g = 'p'
            order by {expr} {'desc' if desc else 'asc'} nulls {'first' if first else 'last'},
                     coalesce(g, '') || h, i limit %s offset 9"""

        def key(row):
            x = row[idx]
            return ((x is None) != first, 0 if x is None else (-x if desc else x),
                    row[-2] + row[-1], row[0])

        expected = [(r[0], r[-2], r[-1]) for r in sorted(source, key=key)]
        for n in (51, 3, 149):
            assert db.execute(sql, (n,), prepare=True).fetchall() == expected[9:9+n], (expr, desc, first, n)

    db.execute("create temporary sequence scanned")
    db.execute("""select i from wide_hits where nextval('scanned') > 0
        order by flag asc nulls last, g || h, i limit 50""").fetchall()
    assert db.execute("select last_value from scanned").fetchone()[0] == len(source)
    try:
        db.execute("""select i from wide_hits where 42 / (12120 - i) >= 0
            order by flag asc nulls last, g || h, i limit 50""").fetchall()
    except psycopg.errors.DivisionByZero:
        db.rollback()
    else:
        raise AssertionError("the filter on the final heap row was skipped")


if __name__ == "__main__":
    with psycopg.connect() as connection:
        check(connection)
