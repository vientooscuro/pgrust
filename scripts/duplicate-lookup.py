"""Two unique lookups by the same key can share a projected sort column."""
import sys

import psycopg


def nodes(tree):
    yield tree
    for child in tree.get("Plans", ()):
        yield from nodes(child)


def check(db, verify_shape=True):
    db.execute("begin")
    db.execute("create temporary table detail(id int primary key, stamp int)")
    db.execute("create temporary table links(id int, parent int, second int)")
    db.execute("insert into links values (1,3,1),(2,1,2),(3,2,3),(4,null,1),(5,9,2)")
    db.execute("insert into detail values (1,15),(2,null),(3,7)")
    db.execute("analyze links")
    db.execute("analyze detail")
    inner = """from links l left join (select * from detail) a on a.id=l.parent
            left join detail b on l.parent=b.id"""
    order = " order by a.stamp nulls last, l.id"
    query = "select l.id,b.stamp " + inner + order
    def scans(sql):
        plan = db.execute("explain (format json, costs off) " + sql).fetchone()[0][0]["Plan"]
        return sum(n.get("Relation Name") == "detail" for n in nodes(plan))
    expected = [(1,7), (2,15), (3,None), (4,None), (5,None)]
    assert db.execute(query).fetchall() == expected
    assert db.execute(query.replace("left join (", "join (")).fetchall() == expected[:3]
    assert db.execute(query.replace("l.parent=b", "l.second=b")).fetchall() == [
        (1,15), (2,None), (3,7), (4,15), (5,None)]
    filtered = query.replace("b.id", "b.id and b.stamp > 10")
    assert db.execute(filtered).fetchall() == [(1,None), *expected[1:]]
    db.execute("create temporary table other(id int)")
    db.execute("insert into other values(1),(2),(3),(4),(5)")
    correlated = "select (select b.stamp " + inner + " where l.id=o.id" + order + " limit 1) from other o order by o.id"
    assert db.execute(correlated).fetchall() == [(r[1],) for r in expected]
    if verify_shape:
        assert scans(query) == 1, scans(query)
        assert scans(correlated) == 1, scans(correlated)
        assert scans(filtered) == 2
        db.execute("set local enable_self_join_elimination=off")
        assert scans(query) == 2
        db.execute("set local enable_self_join_elimination=on")
    db.execute("alter table detail drop constraint detail_pkey")
    db.execute("alter table detail add unique(id) deferrable initially deferred")
    db.execute("insert into detail values (3,9)")
    assert sorted(db.execute("select a.stamp,b.stamp " + inner + " where l.id=1").fetchall()) == [
        (7,7), (7,9), (9,7), (9,9)]
    db.execute("rollback")


if __name__ == "__main__":
    with psycopg.connect(autocommit=True) as db:
        check(db, "--reference" not in sys.argv[1:])
    print("duplicate lookup checks passed")
