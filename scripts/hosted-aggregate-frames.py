"""Check hosted transition, combine and final calls with different frame widths."""
import psycopg


def check(db):
    db.execute("begin")
    try:
        db.execute("create temporary table amounts (k integer, n numeric, label text)")
        db.execute("""insert into amounts values
                      (1, 3.5, 'c'), (1, -1.0, 'a'), (2, null, null), (1, 0.5, 'b')""")
        db.execute("set local plan_cache_mode = force_generic_plan")
        db.execute("""create function pg_temp.wide(s text, a text, b text, c text, d text)
                      returns text language sql immutable strict
                      as $$select s || a || b || c || d$$""")
        db.execute("""create aggregate pg_temp.join4(text, text, text, text)
                      (sfunc = pg_temp.wide, stype = text, initcond = '')""")
        sql = """select sum(n), max(label), string_agg(label, ',' order by label),
                        pg_temp.join4(label, '.', label, '!' order by label)
                 from amounts where k = %s"""
        for key, expected in [
            (1, (3, "c", "a,b,c", "a.a!b.b!c.c!")),
            (2, (None, None, None, "")),
            (3, (None, None, None, "")),
            (1, (3, "c", "a,b,c", "a.a!b.b!c.c!")),
        ]:
            row = db.execute(sql, (key,), prepare=True).fetchone()
            assert row == expected, row
        grouped = db.execute("""select k, min(label), array_agg(label order by label)
                                from amounts group by k order by k""").fetchall()
        assert grouped == [(1, "a", ["a", "b", "c"]), (2, None, [None])], grouped
        print("Aggregate call frames passed")
    finally:
        db.execute("rollback")


if __name__ == "__main__":
    with psycopg.connect(autocommit=True) as conn:
        check(conn)
