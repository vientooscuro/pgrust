"""Exercise selective joined disjunctions without relying on production data."""
import psycopg


def nodes(plan):
    yield plan
    for child in plan.get("Plans", []):
        yield from nodes(child)


def check(db):
    db.execute("begin")
    db.execute("create temporary table refs (id int primary key, owner_id int)")
    db.execute("create temporary table facts (id int primary key, owner_id int, ref_id int)")
    db.execute("insert into refs select i, i % 1000 from generate_series(1, 12000) g(i)")
    db.execute("insert into facts select i, i % 800, i from generate_series(1, 12000) g(i)")
    # An overlapping match, a missing reference, unlinked and indirect-only matches.
    db.execute("insert into facts values (12001, 7, 7), (12002, 7, -1), (12003, 7, null), (12004, null, 7)")
    db.execute("create index on facts(owner_id)")
    db.execute("create index on facts(ref_id)")
    db.execute("create index on refs(owner_id)")
    db.execute("analyze facts")
    db.execute("analyze refs")

    def expected(k, left):
        rows = [(i, i % 800, i) for i in range(1, 12001)]
        rows += [(12001, 7, 7), (12002, 7, -1), (12003, 7, None), (12004, None, 7)]
        result = [(i, ref) for i, owner, ref in rows
                  if (left or (ref or 0) > 0)
                  and (owner == k or ((ref or 0) > 0 and ref % 1000 == k))]
        return len(result), sum((ref or 0) > 0 for _, ref in result), sum(i for i, _ in result) or None

    def query(join, key):
        return f"""
            select count(*), count(r.id), sum(f.id)
            from facts as f {join} join refs as r on f.ref_id = r.id
            where f.owner_id = {key} or r.owner_id = {key}
        """

    def explain(sql):
        return db.execute("explain (format json) " + sql).fetchone()[0][0]["Plan"]

    def shape(sql):
        return [n["Node Type"] for n in nodes(explain(sql))]

    for join in ["left", "inner"]:
        stmt = query(join, "7")
        assert db.execute(stmt).fetchone() == expected(7, join == "left")
        plan = shape(stmt)
        assert "BitmapOr" in plan and "Seq Scan" not in plan, plan

    # A different key on each outer row must rebuild the lookup array.
    grouped = "select k, (" + query("left", "o.k").replace("count(*), count(r.id), ", "") + """
        ) from (values (7), (801), (50000)) as o(k) order by k
    """
    assert db.execute(grouped).fetchall() == [(k, expected(k, True)[2]) for k in [7, 801, 50000]]

    # Filtering the preserved side on an outer join's ON condition would lose rows.
    outer = query("left", "7").replace("where", "and (") + ")"
    assert db.execute(outer).fetchone()[0] == 12004
    assert "BitmapOr" not in shape(outer)
    assert "BitmapOr" not in shape(query("left", "(random() * 1000)::int"))

    # A third relation supplies two distinct owners, one duplicate and a null.
    # The key lookup may narrow the scan, but never replace the original join.
    db.execute("create temporary table links (bucket int, owner_id int)")
    db.execute("insert into links select i / 3, i % 1000 from generate_series(1, 6000) g(i)")
    db.execute("insert into links values (5000, 7), (5000, 7), (5000, 801), (5000, null)")
    db.execute("create index on links(bucket)")
    db.execute("analyze links")
    members = query("left", "k.owner_id").replace("where", "join links as k on") + " where k.bucket = 5000"
    total = tuple(2 * a + b for a, b in zip(expected(7, True), expected(801, True)))
    assert db.execute(members).fetchone() == total
    # A hash join can still scan refs for direct matches with an unrelated
    # owner. Only the lookup probes and the facts restriction must be indexed.
    plan = list(nodes(explain(members)))
    assert any(n.get("Relation Name") == "facts" and n["Node Type"] == "Bitmap Heap Scan"
               and any(c["Node Type"] == "BitmapOr" for c in n.get("Plans", [])) for n in plan)
    assert {n.get("Relation Name") for n in plan if n.get("Parent Relationship") == "InitPlan"
            and n["Node Type"] in ("Index Scan", "Bitmap Heap Scan")} == {"links", "refs"}

    db.execute("update refs set owner_id = 7 where id <= 6000")
    db.execute("analyze refs")
    assert "BitmapOr" not in shape(query("left", "7"))
    db.execute("rollback")


if __name__ == "__main__":
    with psycopg.connect(autocommit=True) as db:
        check(db)
    print("joined disjunction checks passed")
