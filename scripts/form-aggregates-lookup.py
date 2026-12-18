"""A full hash aggregate is not a point lookup when the preserved side is a singleton."""
import psycopg


def nodes(plan):
    yield plan
    for child in plan.get("Plans", []):
        yield from nodes(child)


def plan(db, sql):
    return db.execute("explain (analyze, buffers, timing off, format json) " + sql).fetchone()[0][0]["Plan"]


def check(db):
    db.execute("begin")
    db.execute("set local statement_timeout = '4s'")
    db.execute("create temporary table accounts(id int primary key, code int)")
    db.execute("create temporary table links(owner int, code int)")
    db.execute("create temporary table events(id int primary key, owner int, active bool)")
    db.execute("insert into accounts select i, 2*i from generate_series(1, 4096) s(i)")
    db.execute("insert into links select i%4096, i%4096 from generate_series(1, 8192) s(i)")
    db.execute("insert into events select i, i%4096, false from generate_series(1, 256) s(i)")
    for table in ("accounts", "links", "events"):
        db.execute("analyze " + table)
    grouped = """
        select e.id, m.code, a.code from events e
        left join (select owner, min(code) as code from links group by owner) m on m.owner=e.owner
        left join accounts a on a.id=coalesce(m.code,e.owner)
        where e.active and coalesce(m.code,0)>=0
        order by e.id+0 limit 50
    """
    empty = plan(db, grouped)
    assert any(p.get("Join Type") == "Right" for p in nodes(empty))
    assert empty["Actual Rows"] == 0
    # The eager aggregate would touch at least 32 local pages.
    assert empty.get("Local Hit Blocks", 0) + empty.get("Local Read Blocks", 0) < 8
    assert db.execute(grouped, prepare=True).fetchall() == []
    # Retain the singleton estimate while exercising duplicate, null and missing keys.
    db.execute("insert into events values (257,3,true),(258,3,true),(259,null,true),(260,4096,true)")
    assert db.execute(grouped, prepare=True).fetchall() == [
        (257, 3, 6), (258, 3, 6), (259, None, None), (260, None, 8192),
    ]
    direct = """
        select e.id, a.code, b.code from events e
        left join accounts a on a.id=e.owner
        left join accounts b on b.id=a.code
        where e.id=260 limit 50
    """
    assert all(p.get("Join Type") != "Right" for p in nodes(plan(db, direct)))
    assert db.execute(direct).fetchall() == [(260, 8192, None)]
    db.execute("rollback")


if __name__ == "__main__":
    with psycopg.connect(autocommit=True) as db:
        check(db)
    print("Grouped and direct lookup checks passed")
