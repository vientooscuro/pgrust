"""Estimate groups on an outer key and dependent lookup columns once."""
import psycopg


def check(db):
    db.execute("begin")
    db.execute("create temporary table labels(id int unique, title text)")
    db.execute("insert into labels select i, i::text from generate_series(1, 32) g(i)")
    db.execute("insert into labels values (null, 'unused'), (null, 'also unused')")
    db.execute("create temporary table facts(id int, part int)")
    db.execute("""
        insert into facts
        select case when i <> 31 then i end, j
        from generate_series(0, 31) g(i), generate_series(1, 64) h(j)
    """)
    db.execute("create temporary table pairs(id int, part int, title text, unique(id, part))")
    db.execute("""
        insert into pairs
        select i, j, (i * 100 + j)::text from generate_series(1, 32) g(i), generate_series(1, 2) h(j)
    """)
    for rel in ("labels", "facts", "pairs"):
        db.execute("analyze " + rel)

    query = """
        select f.id, l.title, count(*)
        from (select id, part from facts group by id, part) f
        left join labels l on l.id = f.id
        group by f.id, l.title
    """

    def estimate(sql):
        plan = db.execute("explain (format json) " + sql).fetchone()[0][0]["Plan"]
        return plan["Plan Rows"]

    def independent(sql):
        return sql.replace("l.title, count", "max(l.title), count").replace("group by f.id, l.title", "group by f.id")

    expected = [(i, str(i) if i else None, 64) for i in range(31)] + [(None, None, 64)]
    ordered = query + " order by f.id, l.title"
    assert db.execute(ordered).fetchall() == expected
    assert db.execute(ordered + " limit 8 offset 25").fetchall() == expected[25:]
    base = estimate(independent(query))
    assert estimate(query) == base
    assert estimate(query.replace("l.id = f.id", "f.id = l.id")) == base

    # A single component of a unique key does not determine the value.
    multi = query.replace("labels", "pairs")
    assert estimate(multi) > base
    assert len(db.execute(multi).fetchall()) == 62
    composite = multi.replace("(select id, part from facts group by id, part)", "facts")
    composite = composite.replace("l.id = f.id", "l.id = f.id and l.part = f.part")
    composite += ", f.part"
    assert estimate(composite) == estimate(independent(composite))
    # An extra predicate can choose a real row for some members of a
    # group and the NULL-extended row for others.
    filtered = query.replace("l.id = f.id", "l.id = f.id and f.part < 10")
    assert estimate(filtered) > base
    assert len(db.execute(filtered).fetchall()) == 62
    assert estimate(query.replace("l.id = f.id", "l.id < f.id")) > base
    assert estimate(query.replace("l.id = f.id", "l.id = f.id::bigint")) > base
    assert estimate(query.replace("l.id = f.id", "l.id::text = f.id::text collate \"C\"")) > base
    db.execute("rollback")


if __name__ == "__main__":
    with psycopg.connect(autocommit=True) as db:
        check(db)
    print("lookup grouping checks passed")
