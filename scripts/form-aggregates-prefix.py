"""A serial page beyond a UNION ALL prefix must price the next arm's startup."""

import psycopg


def nodes(plan):
    yield plan
    for child in plan.get("Plans", []):
        yield from nodes(child)


def check(db):
    db.execute("begin")
    db.execute("create temporary table labels(id int primary key, v text)")
    db.execute("insert into labels select i, repeat('x', 192) from generate_series(1, 20000) g(i)")
    db.execute("create temporary table history(id int, ref int, category int)")
    db.execute("insert into history select i, i * 3, i / 600 from generate_series(1, 12000) g(i)")
    db.execute("create index on history(category)")
    db.execute("analyze labels")
    db.execute("analyze history")

    def scan(sql):
        plan = db.execute("explain (format json) " + sql).fetchone()[0][0]["Plan"]
        return [n["Node Type"] for n in nodes(plan) if n.get("Relation Name") == "labels"]

    arm = "select h.id, l.v from history h left join labels l on l.id = h.ref where h.category = 1"
    for cast in ("int", "smallint"):
        page = f"(select -1::{cast}, null::text) union all ((select -2, null::text) union all ({arm}))"
        assert scan(page) == ["Seq Scan"]
        assert scan(page + " limit 7") == ["Index Scan"]
        assert scan(page + " limit (3 + 2) offset 2") == ["Index Scan"]
        assert scan(page + " order by 1 limit 7") == ["Seq Scan"]
        assert scan(page.replace("union all", "union") + " limit 7") == ["Seq Scan"]
        assert db.execute(page + " limit 1 offset 1").fetchall() == [(-2, None)]
        assert db.execute(page + " limit (3 + 2) offset 2").fetchall() == [
            (i, "x" * 192) for i in range(600, 605)
        ]
        # Reaching the page in the prefix must not evaluate the tail.
        raises = page.replace("h.id, l.v", "1 / (h.id - h.id), l.v")
        assert db.execute(raises + " limit 2").fetchall() == [(-1, None), (-2, None)]
    # The estimate is one row, but the two predicates are correlated.
    # This arm alone fills the page. Do not charge for the lookup.
    db.execute("create temporary table prefix(a int, b int)")
    db.execute("insert into prefix select i % 100, i % 100 from generate_series(1, 1000) g(i)")
    db.execute("analyze prefix")
    many = "select -a, null::text from prefix where a = 1 and b = 1"
    query = f"({many}) union all ({arm}) limit 7"
    plan = db.execute("explain (format json) " + query).fetchone()[0][0]["Plan"]
    assert [n["Plan Rows"] for n in nodes(plan) if n.get("Relation Name") == "prefix"] == [1]
    assert db.execute(query).fetchall() == [(-1, None)] * 7
    assert scan(query) == ["Seq Scan"]
    series = query.replace(many, "select generate_series(1, 12), null::text")
    assert scan(series) == ["Seq Scan"]
    assert db.execute(series).fetchall() == [(i, None) for i in range(1, 8)]
    db.execute("rollback")


if __name__ == "__main__":
    with psycopg.connect(autocommit=True) as db:
        check(db)
    print("serial union page checks passed")
