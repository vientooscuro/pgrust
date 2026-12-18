"""A lookup of a direct key or its parent's key must retain the original join."""
import psycopg


def nodes(plan):
    yield plan
    for child in plan.get("Plans", []):
        yield from nodes(child)


def check(db):
    db.execute("begin")
    db.execute("create temporary table codes(id int primary key, code text)")
    db.execute("insert into codes select i, (i % 1000)::text from generate_series(1, 2000) g(i)")
    db.execute("create temporary table facts(id int primary key, parent int, code_id int)")
    db.execute("""
        insert into facts
        select i, i % 2000, case when i <= 2000 then i end
        from generate_series(1, 24000) g(i)
    """)
    db.execute("""
        insert into facts values (24001, null, 7), (24002, -1, 7),
            (24003, 7, null), (24004, 1007, 7), (24005, null, null)
    """)
    db.execute("create index on facts(parent)")
    db.execute("create index on facts(code_id)")
    db.execute("analyze facts")
    db.execute("analyze codes")
    stmt = """
        select count(*), sum(f.id), count(p.id)
        from facts f left join codes a on f.code_id = a.id
        left join facts p on p.id = f.parent
        left join codes b on p.code_id = b.id
        where a.code = '7' or b.code = '7'
    """

    def uses_bitmap(sql):
        plan = db.execute("explain (format json) " + sql).fetchone()[0][0]["Plan"]
        return any(n.get("Relation Name") == "facts"
                   and any(c["Node Type"] == "BitmapOr" for c in n.get("Plans", []))
                   for n in nodes(plan))

    ids = [i for i in range(1, 24001) if i % 1000 == 7] + [24001, 24002, 24003, 24004]
    assert db.execute(stmt).fetchone() == (len(ids), sum(ids), len(ids) - 2)
    assert uses_bitmap(stmt)

    # The two lookups must rebind when the outer text key changes.
    sub = stmt.replace("count(*), sum(f.id), count(p.id)", "sum(f.id)").replace("'7'", "o.code")
    outer = "select (" + sub + ") from (values (1,'7'), (2,'8'), (3,null)) as o(id,code) order by o.id"
    assert db.execute(outer).fetchall() == [(sum(ids),), (sum(range(8, 24001, 1000)),), (None,)]

    assert not uses_bitmap(stmt.replace("b.code = '7'", "b.code = '8'"))
    assert not uses_bitmap(stmt.replace("'7'", "random()::text"))
    assert not uses_bitmap(stmt.replace("where", "and (") + ")")
    assert not uses_bitmap(stmt.replace("f.parent", "f.parent + 1"))
    db.execute("rollback")


if __name__ == "__main__":
    with psycopg.connect(autocommit=True) as db:
        check(db)
    print("joined hierarchy checks passed")
