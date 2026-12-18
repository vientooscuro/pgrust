"""Check pagination ordered by columns from two joined relations on a disposable PGRust."""
from datetime import date, timedelta

import psycopg


def nodes(plan):
    yield plan
    for child in plan.get("Plans", ()):
        yield from nodes(child)


def check(db):
    db.execute("begin")
    db.execute("create temporary table links(id int primary key, item int)")
    db.execute("create temporary table catalog_items(id int primary key, starts date, quota int)")
    db.execute("create temporary table facts(id int primary key, item int, at_time int)")
    db.execute("insert into links select i, i % 1000 + 1 from generate_series(1,2300) g(i)")
    db.execute("""
        insert into catalog_items
        select i, date '2026-01-01' + (i % 29), 2 from generate_series(1,990) g(i)
    """)
    db.execute("""
        insert into facts
        select i, i % 1000 + 1, i / 2000 from generate_series(1,27000) g(i)
    """)
    db.execute("create index on facts(item)")
    for table in ("links", "catalog_items", "facts"):
        db.execute("analyze " + table)

    query = """
        select d.id, c.starts, f.id
        from links d
        left join catalog_items c on c.id = d.item
        left join facts f on f.item = d.item and c.quota = (
            select count(*) from facts x
            where x.item = f.item and
              (x.at_time < f.at_time or (x.at_time = f.at_time and x.id <= f.id)))
    """
    page = " order by c.starts desc nulls last, d.item desc, d.id desc limit 10 offset 3"
    plan = db.execute("explain (format json) " + query + page).fetchone()[0][0]["Plan"]
    # The sort should not need a single fact. A sort above the last
    # join computes a correlated count for every candidate on that side.
    inputs = [
        {n["Relation Name"] for n in nodes(p) if "Relation Name" in n}
        for p in nodes(plan) if p["Node Type"] == "Sort" and "starts" in str(p["Sort Key"])
    ]
    assert {"links", "catalog_items"} in inputs, inputs

    expected = []
    for link in range(1, 2301):
        item = link % 1000 + 1
        starts = date(2026, 1, 1) + timedelta(days=item % 29) if item <= 990 else None
        second = ((item - 1) or 1000) + 1000 if starts else None
        expected.append((link, starts, second))
    expected.sort(key=lambda r: (r[1] or date.min, r[0] % 1000, r[0]), reverse=True)
    assert db.execute(query + page).fetchall() == expected[3:13]
    # All matching rows are filtered out. An actual limit on the sort's
    # input would lose the null-extended rows at the end of the order.
    missing = [r for r in expected if r[2] is None]
    assert db.execute(query + " where f.id is null" + page).fetchall() == missing[3:13]
    db.execute("rollback")


if __name__ == "__main__":
    with psycopg.connect(autocommit=True) as conn:
        check(conn)
