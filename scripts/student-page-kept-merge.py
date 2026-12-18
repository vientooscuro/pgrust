"""An empty nest must not prefetch a kept merge run belonging to its inner."""
import psycopg


def walk(node):
    yield node
    for sub in node.get("Plans", []):
        yield from walk(sub)


def check(db):
    db.execute("begin")
    for opt in ("enable_hashjoin=off", "enable_material=off", "enable_hashagg=off",
                "join_collapse_limit=1", "max_parallel_workers_per_gather=0"):
        db.execute("set local " + opt)
    db.execute("create temp table d(id int, owner int, visible bool)")
    db.execute("create temp table m(k int, owner int)")
    db.execute("create temp table p(k int, qty int)")
    db.execute("insert into d values(1,2,false),(2,1,false),(3,3,false),(4,1,false),(5,null,false)")
    db.execute("insert into m values(1,1),(1,1),(2,1),(3,2),(null,2),(12,2)")
    db.execute("insert into p select i%10, i from generate_series(1,12000) as t(i)")
    db.execute("create temp table one(id int)")
    db.execute("insert into one values (1)")
    for table in ("d", "m", "p", "one"):
        db.execute("analyze " + table)
    sql = """select d.id, z.k, z.n, z.nr from d
        left join lateral (
            select a.k, a.n, b.nr
            from (select k,count(*) as n from m where owner=d.owner group by k) as a
            left join (select k,count(*) as nr from p cross join one
                       where one.id is not null group by k) as b on a.k=b.k
            offset 0
        ) as z on true
        where d.visible order by d.id, z.k"""
    plan = db.execute("explain (analyze, timing off, summary off, buffers, format json) " + sql).fetchone()[0][0]["Plan"]
    nodes = list(walk(plan))
    assert any(n["Node Type"] == "Merge Join" for n in nodes)
    assert any(n["Node Type"] == "Nested Loop" and n["Actual Rows"] == 0 for n in nodes)
    # Counters of embedded nodes can be absent even for an eager build.
    # Reading only d cannot account for the 50+ blocks of p.
    assert plan.get("Local Hit Blocks", 0) + plan.get("Local Read Blocks", 0) < 8

    error = sql.replace("owner=d.owner", "owner=d.owner and 1/(owner-2)=0")
    assert db.execute(error).fetchall() == []
    db.execute("create temp sequence calls")
    volatile = sql.replace("owner=d.owner", "case when owner=d.owner then nextval('calls')>0 end")
    assert db.execute(volatile).fetchall() == []
    assert db.execute("select is_called from calls").fetchone() == (False,)
    db.execute("update d set visible=true")
    expected = [
        (1, 3, 1, 1200), (1, 12, 1, None), (1, None, 1, None),
        (2, 1, 2, 1200), (2, 2, 1, 1200), (3, None, None, None),
        (4, 1, 2, 1200), (4, 2, 1, 1200), (5, None, None, None),
    ]
    assert db.execute(sql).fetchall() == expected
    assert db.execute(volatile).fetchall() == expected
    assert db.execute("select currval('calls')").fetchone() == (9,)
    db.execute("set local work_mem='64kB'")
    db.execute("declare page_rows no scroll cursor for " + sql)
    assert db.execute("fetch 2 from page_rows").fetchall() == expected[:2]
    assert db.execute("fetch all from page_rows").fetchall() == expected[2:]
    db.execute("close page_rows")
    db.execute("savepoint before_error")
    try:
        db.execute(error)
    except psycopg.errors.DivisionByZero:
        db.execute("rollback to savepoint before_error")
    else:
        raise AssertionError("a required merge input hid an error")
    db.execute("rollback")


if __name__ == "__main__":
    with psycopg.connect(autocommit=True) as db:
        check(db)
