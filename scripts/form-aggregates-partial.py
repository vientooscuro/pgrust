"""Keep correlated index probes but price all pages in an unbounded partial scan."""
import psycopg


with psycopg.connect(autocommit=True) as db:
    db.execute("begin")
    db.execute("set local statement_timeout='4s'")
    db.execute("set local max_parallel_workers_per_gather=0")
    db.execute("""
        create temporary table spread as
        select n as id, n+((n*7)%17)*200 as k,
            case when n%5=1 then 'q' else 'z' end as kind, n%59=0 as picked, repeat('m',219) as payload
        from generate_series(1,12000) as g(n)
    """)
    db.execute("create index spread_part on spread(k) where kind='q'")
    db.execute("analyze spread")
    def visit(x):
        yield x
        for y in x.get('Plans',[]):yield from visit(y)

    def plan(sql):
        return db.execute("explain (format json) "+sql).fetchone()[0][0]["Plan"]

    def scans(q):
        return [x["Node Type"] for x in visit(plan(q)) if "Scan" in x["Node Type"]]

    full = "select count(*) from spread where kind='q' and picked"
    expected = [n for n in range(1,12001) if n%5==1 and n%59==0]
    assert db.execute(full).fetchone() == (len(expected),)
    keyed = full+" and k between 7500 and 7799"
    assert db.execute(keyed).fetchone() == (sum(7500 <= n+(n*7%17)*200 <= 7799 for n in expected),)
    assert scans(keyed)==["Index Scan"]
    assert scans("select count(*) from spread where kind='q'")==["Index Only Scan"]
    early = "select k from spread where kind='q' and picked"
    assert scans(early+" limit 1")==["Index Scan"]
    assert scans(early+" order by k limit 1")==["Index Scan"]
    assert db.execute(early+" order by k limit 1").fetchone()==(min(n+(n*7%17)*200 for n in expected),)
    db.execute("create index by_key on spread(k) where k>=13000")
    assert scans("select count(*) from spread where k>=13000 and picked")==["Index Scan"]
    correlated = """
        select n,(select count(*) from spread where kind='q' and picked and k=n)
        from (values(836),(7410),(null::int)) v(n)
    """
    assert "Index Scan" in scans(correlated)
    assert db.execute(correlated).fetchall() == [
        (k,sum(n+(n*7%17)*200 == k for n in expected)) for k in (836,7410,None)
    ]
    # Changing the cost must not remove the underlying path.
    db.execute("set local enable_bitmapscan=off")
    db.execute("set local enable_seqscan=off")
    assert scans(full)==["Index Scan"]
    assert db.execute(full).fetchone()==(len(expected),)
    db.execute("set local enable_bitmapscan=on")
    db.execute("set local enable_seqscan=on")
    for query in (full,full+" limit 50"):
        shape = scans(query)
        assert shape == ["Bitmap Heap Scan","Bitmap Index Scan"], shape
    db.execute("rollback")
print("partial index checks passed")
