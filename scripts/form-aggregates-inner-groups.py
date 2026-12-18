"""A grouping on one side of an inner equality cannot outgrow that input."""

import psycopg


def check(db):
    db.execute("begin")
    db.execute("create temporary table dim(id int, code text, label int, live bool)")
    db.execute("insert into dim select i, i::text, i % 8, i % 4 = 0 from generate_series(1,40) g(i)")
    db.execute("create temporary table facts(id int, n int)")
    db.execute("insert into facts select i % 40, i from generate_series(1,4000) g(i)")
    db.execute("analyze dim")
    db.execute("analyze facts")
    sql = """select f.id, d.code, d.label, count(*)
        from facts f inner join dim d on d.id = f.id
        where d.live group by f.id, d.code, d.label"""

    def estimate(s):
        return db.execute("explain (format json) " + s).fetchone()[0][0]["Plan"]["Plan Rows"]

    expected = [(i, str(i), i % 8, 100) for i in range(4, 40, 4)]
    assert db.execute(sql + " order by 1").fetchall() == expected
    assert estimate(sql) == 10
    assert estimate(sql.replace("d.id = f.id", "f.id = d.id")) == 10
    assert estimate(sql.replace("facts f inner join dim d", "dim d inner join facts f")) == 10
    extra = sql.replace("where d.live", "left join facts u on u.n = f.id where d.live")
    assert estimate(extra) == 10
    # A non-equality, a cast, or another key from the many side can
    # distinguish multiple groups for just one dimension row.
    assert estimate(sql.replace("d.id = f.id", "d.id >= f.id")) > 10
    assert estimate(sql.replace("d.id = f.id", "d.id = f.id::bigint")) > 10
    assert estimate(sql + ", f.n") > 10
    outer = sql.replace("inner join", "left join").replace("where d.live", "and d.live")
    assert estimate(outer) > 10
    assert len(db.execute(outer).fetchall()) == 40
    # No unique or foreign-key constraint is needed. The estimate
    # must use filtered rows, not distinct join keys.
    db.execute("insert into dim values (4, 'other', 1, true), (4, '4', 4, true), (null, 'null', 0, true)")
    db.execute("insert into facts values (null, 0)")
    db.execute("analyze dim")
    db.execute("analyze facts")
    assert estimate(sql) == 13
    rows = db.execute(sql + " order by 1, 2").fetchall()
    assert rows == [(4, "4", 4, 200), (4, "other", 1, 100)] + expected[1:]
    db.execute("rollback")


if __name__ == "__main__":
    with psycopg.connect(autocommit=True) as db:
        check(db)
    print("inner grouping bounds passed")
