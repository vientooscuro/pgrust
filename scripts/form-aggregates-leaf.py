"""Exercise ascending and descending B-tree edges on correlated int4 probes."""
from collections import Counter
import psycopg


def walk(node):
    yield node
    for child in node.get("Plans", []):
        yield from walk(child)


def probe(db, counts):
    low,high=-(1<<31),(1<<31)-1
    values=[16383,16385,16384,high,high-1,None,16387,high,low,low+1,4,None]
    inputs=",".join(f"({n},({k if k is not None else 'null'})::int)" for n,k in enumerate(values))
    sql=f"""
        select v.n,(select count(*) from leaf_edge t where t.k=v.k offset 0)
        from (values {inputs}) v(n,k) order by v.n
    """
    plan=db.execute("explain (format json) "+sql).fetchone()[0][0]["Plan"]
    assert sum(n["Node Type"]=="Bitmap Index Scan" for n in walk(plan))==1
    assert db.execute(sql).fetchall()==[(i,counts[k] if k is not None else 0) for i,k in enumerate(values)]


def check(db):
    db.execute("begin")
    db.execute("set local statement_timeout='4s'")
    db.execute("set local enable_seqscan=off")
    db.execute("set local enable_indexscan=off")
    db.execute("set local enable_indexonlyscan=off")
    db.execute("""
        create temporary table leaf_edge as
        select i*4 k from generate_series(1,4096) g(i) cross join generate_series(1,2) r(n)
    """)
    db.execute("insert into leaf_edge select null from generate_series(1,12)")
    db.execute("analyze leaf_edge")
    counts=Counter({k*4:2 for k in range(1,4097)})
    for order in ("asc nulls last","asc nulls first","desc nulls first","desc nulls last"):
        db.execute("create index edge_index on leaf_edge(k "+order+")")
        db.execute("savepoint before_append")
        probe(db,counts)
        db.execute("insert into leaf_edge values(2147483647),(-2147483648),(2147483647)")
        changed=counts.copy()
        changed.update([2147483647,-2147483648,2147483647])
        probe(db,changed)
        db.execute("insert into leaf_edge select i from generate_series(16385,17500) g(i)")
        changed.update(range(16385,17501))
        probe(db,changed)
        db.execute("set local enable_indexscan=on")
        db.execute("set local enable_bitmapscan=off")
        assert db.execute("select count(*) from leaf_edge where k is null").fetchone()==(12,)
        for direction in ("asc","desc"):
            sql=f"select k from leaf_edge where k>=16384 order by k {direction} limit 13"
            rows=sorted((k for k in changed.elements() if k>=16384),reverse=direction=="desc")
            assert db.execute(sql).fetchall()==[(k,) for k in rows[:13]]
        db.execute("rollback to before_append")
        probe(db,counts)
        db.execute("drop index edge_index")
    db.execute("rollback")


with psycopg.connect(autocommit=True,prepare_threshold=None) as db:
    check(db)
print("int4 edge checks passed")
