"""Price narrow bitmap aggregates on the projected page only."""

import psycopg


def nodes(n):
    yield n
    for c in n.get("Plans", []):
        yield from nodes(c)


def check(db):
    db.execute("begin")
    db.execute("create temporary table clients(id int primary key, name text)")
    db.execute("insert into clients select i,'name-'||i::text from generate_series(1,192) g(i)")
    db.execute("create temporary table events(client int, amount int, status text, payload text)")
    db.execute("""insert into events select case when i%24=0 then ((i/24)*127)%192+1 end,
             i,case when i<=2500 then 'live' else 'old' end, repeat('x', 244)
             from generate_series(1,9000) g(i)""")
    db.execute("create index on events(client)")
    db.execute("create index on events(status)")
    db.execute("analyze events")
    db.execute("analyze clients")
    q = """select c.id,
        (select count(*) from events e where e.client=c.id and e.status='live'),
        (select sum(e.amount) from events e where e.client=c.id and e.status='live')
        from clients c order by c.name"""

    def scans(sql):
        plan = db.execute("explain (format json) " + sql).fetchone()[0][0]["Plan"]
        return [n["Node Type"] for n in nodes(plan) if n.get("Relation Name") == "events"]

    def direct(sql):
        return sql.replace("'live')", "'live' offset 0)")

    assert db.execute(q + " limit 0").fetchall() == []
    for suffix in (" limit 50", " limit 40 offset 10", " limit 160", ""):
        sql = q + suffix
        assert db.execute(sql).fetchall() == db.execute(direct(sql)).fetchall()
    assert scans(q + " limit 50") == ["Bitmap Heap Scan"] * 2
    assert scans(q + " limit 40 offset 10") == ["Bitmap Heap Scan"] * 2
    assert scans(q + " limit 160") == ["Index Scan"] * 2
    assert scans(q) == ["Index Scan"] * 2
    # Many bitmap candidates remain expensive even with a selective
    # residual condition. Preserve the grouped alternative.
    db.execute("update events set client = (amount * 127) % 192 + 1")
    db.execute("analyze events")
    wide = q + " limit 50"
    assert scans(wide) == ["Index Scan"] * 2
    assert db.execute(wide).fetchall() == db.execute(direct(wide)).fetchall()
    db.execute("rollback")


if __name__ == "__main__":
    with psycopg.connect(autocommit=True) as db:
        check(db)
    print("bitmap page checks passed")
