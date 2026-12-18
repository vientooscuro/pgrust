"""Cover a single grouped pass over a correlated aggregate on a left join."""
import psycopg


def nodes(plan):
    yield plan
    for child in plan.get("Plans", []):
        yield from nodes(child)


def check(db):
    db.execute("begin")
    db.execute("create temporary table people(id int primary key, name text)")
    db.execute("insert into people select i, i::text from generate_series(1, 64) g(i)")
    db.execute("insert into people values (65, null), (66, '1')")
    db.execute("create temporary table history(name text, v int)")
    db.execute("""
        insert into history
            select (i % 60)::text, case when i % 7 <> 0 then i end
            from generate_series(1, 12000) g(i)
    """)
    db.execute("insert into history values (null, 99), ('60', null)")
    db.execute("create index on history(name)")
    db.execute("analyze history")
    db.execute("analyze people")

    stmt = """
        select p.id, a.n, a.m, a.n + a.m, a.last_v
        from people p left join lateral (
            select count(*) as n, count(h.v) as m, max(h.v) as last_v
            from history h where h.name = p.name
        ) as a on true
    """
    order = " order by a.last_v, p.id limit 100"

    def grouped(sql):
        plan = db.execute("explain (format json) " + sql).fetchone()[0][0]["Plan"]
        return any(n["Node Type"] == "Aggregate" and n.get("Group Key") for n in nodes(plan))

    values = []
    for person in range(1, 67):
        key = 1 if person == 66 else person
        rows = [i for i in range(1, 12001) if i % 60 == key]
        valid = [i for i in rows if i % 7 != 0]
        total = len(rows) + (key == 60)
        values.append((person, total, len(valid), total + len(valid), max(valid, default=None)))
    values.sort(key=lambda r: (r[-1] is None, r[-1], r[0]))
    assert db.execute(stmt + order).fetchall() == values
    assert grouped(stmt + order)

    # A selective lookup or an early limit must retain per-key index probes.
    assert not grouped(stmt + " where p.id = 1" + order)
    assert not grouped(stmt + " order by p.id limit 1")
    assert not grouped(stmt + " left join people x on x.id = a.n" + order)
    assert not grouped(stmt.replace("on true", "on p.id > 1") + order)
    assert not grouped(stmt.replace("count(h.v)", "count(random())") + order)
    assert not grouped(stmt.replace("count(h.v)", "count(1 / h.v)") + order)
    assert not grouped(stmt.replace("h.name = p.name", "h.name is not distinct from p.name") + order)
    assert not grouped(stmt.replace("p.id, a.n,", "p.id, a,") + order)
    # Too few distinct keys on the outer side, even without a where clause.
    db.execute("delete from people where id > 2")
    db.execute("analyze people")
    assert not grouped(stmt + order)
    db.execute("rollback")


if __name__ == "__main__":
    with psycopg.connect(autocommit=True) as db:
        check(db)
    print("lateral aggregate checks passed")
