"""A self-join can leave the merge column pinned by a scan equality."""
import psycopg


def nodes(plan):
    yield plan
    for child in plan.get("Plans", ()):
        yield from nodes(child)


def check(db):
    db.execute("begin")
    db.execute("set local enable_hashjoin=off")
    db.execute("set local enable_nestloop=off")
    db.execute("create temp table parent(id int primary key, grp int)")
    db.execute("insert into parent select i, case when i%29<>0 then i/20 end from generate_series(1,5000) t(i)")
    db.execute("create index parent_grp on parent(grp)")
    db.execute("create temp table aux(k int primary key, payload text)")
    db.execute("insert into aux select i, i::text from generate_series(1,250) t(i)")
    db.execute("create temp table edge(id int primary key, parent int)")
    db.execute("insert into edge select i, i%5000 from generate_series(1,5000) t(i)")
    db.execute("create index edge_fk on edge(parent)")
    for table in ("parent", "aux", "edge"):
        db.execute("analyze " + table)
    base = """
        select a.id, b.payload from parent a
        join edge e on e.parent=a.id
        join parent c on c.id=e.parent
        join aux b on b.k=a.grp
        where c.grp"""
    single = base + "=7"
    plan = db.execute("explain (analyze,timing off,format json) " + single).fetchone()[0][0]["Plan"]
    assert any(n["Node Type"] == "Merge Join" and n["Plans"][0].get("Relation Name") == "parent"
               for n in nodes(plan))

    def expected(*groups):
        return [(i, str(i // 20)) for i in range(1, 5000) if i % 29 and i // 20 in groups and i >= 20]

    assert sorted(db.execute(single).fetchall()) == expected(7)
    assert sorted(db.execute(base + " in (7,1)").fetchall()) == expected(1, 7)
    db.execute("set local plan_cache_mode=force_generic_plan")
    db.execute("prepare by_key(int) as " + base + "=$1")
    for key in (7, 2, None, 7):
        sql = f"execute by_key({key if key is not None else 'null'})"
        assert sorted(db.execute(sql).fetchall()) == expected(key)
    db.execute("rollback")


if __name__ == "__main__":
    with psycopg.connect(autocommit=True) as db:
        check(db)
