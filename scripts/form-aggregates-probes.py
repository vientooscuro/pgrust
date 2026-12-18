"""A selective lookup can pass many repeated keys to the next index."""
import psycopg


def nodes(plan):
    yield plan
    for child in plan.get("Plans", []):
        yield from nodes(child)


def check(db):
    db.execute("begin")
    db.execute("create temporary table people(id int primary key, active bool)")
    db.execute("insert into people select i, i <= 240 from generate_series(1,18000) g(i)")
    db.execute("create temporary table roster(person int, team int)")
    db.execute("insert into roster select i % 120 + 1, i from generate_series(1,3000) g(i)")
    db.execute("create temporary table marks(person int, slot int, seq int)")
    db.execute("insert into marks select i % 550 + 1, i / 550, i from generate_series(1,38500) g(i)")
    db.execute("create index on marks(person)")
    for rel in ["people", "roster", "marks"]:
        db.execute("analyze " + rel)
    stmt = """
        select count(*), sum(m.seq) from roster r
        join people p on p.id = r.person
        join marks m on m.person = r.person
        where p.active and m.slot % 17 = 0 and m.slot % 23 = 0
    """

    def cached(sql):
        obj = db.execute("explain (analyze, timing off, format json) " + sql).fetchone()[0][0]
        return next((n for n in nodes(obj["Plan"]) if n["Node Type"] == "Memoize"
                     and n["Plans"][0].get("Relation Name") == "marks"), None)

    # A key can be absent, have one match, or have several. Replays
    # must produce the complete result with its original multiplicity.
    for query, slots in [(stmt, [0]), (stmt.replace("and m.slot % 23 = 0", ""), [0, 17, 34, 51, 68])]:
        seq = [x * 550 + i for x in slots for i in range(120) if x or i]
        assert db.execute(query).fetchone() == (25 * len(seq), 25 * sum(seq))
        memo = cached(query)
        assert memo and memo["Plans"][0]["Actual Loops"] == 120
        assert memo["Cache Hits"] == 2880 and memo["Cache Misses"] == 120

    assert cached(stmt.replace("r.person", "r.team")) is None
    assert cached(stmt + " and random() < m.seq") is None
    db.execute("set local enable_memoize = off")
    assert cached(stmt) is None
    db.execute("rollback")


if __name__ == "__main__":
    with psycopg.connect(autocommit=True) as db:
        check(db)
    print("sampled probe checks passed")
