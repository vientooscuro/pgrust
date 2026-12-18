"""A backward btree scan reverses the entire ordered TID stream, including postings."""
import psycopg


def check(db):
    db.execute("set local statement_timeout='4s'")
    db.execute("set local enable_seqscan=off")
    db.execute("set local enable_bitmapscan=off")
    db.execute("create temporary table repeats(k int, i int, payload text)")
    db.execute("""insert into repeats
        select case when i%7>=2 then i%5 end, i, repeat('x',55)
        from generate_series(1,3600) i""")
    db.execute("create index repeats_k on repeats(k)")
    db.execute("analyze repeats")
    def scan(columns, predicate, direction, start=0, size=3600):
        q = f"""select {columns} from repeats where {predicate}
                order by k {direction} limit {size} offset {start}"""
        plan = db.execute("explain (format json) "+q).fetchone()[0][0]["Plan"]
        leaf = plan["Plans"][0]
        assert leaf["Node Type"] == ("Index Only Scan" if columns=="k" else "Index Scan")
        assert leaf["Scan Direction"] == ("Backward" if direction=="desc" else "Forward")
        return db.execute(q).fetchall()
    for predicate in ("true", "k is not null", "k between 1 and 3"):
        forward = scan("k, i",predicate,"asc")
        assert all(x[1]<y[1] for x,y in zip(forward,forward[1:]) if x[0]==y[0])
        backward = scan("k, i",predicate,"desc")
        assert backward==forward[::-1], (predicate,sum(a!=b for a,b in zip(backward,reversed(forward))))
        assert scan("k, i",predicate,"desc",17,50)==backward[17:67]
        assert scan("k",predicate,"desc")==[(k,) for k,_ in backward]


with psycopg.connect(autocommit=True,prepare_threshold=None) as db:
    db.execute("begin")
    try:
        check(db)
    finally:
        db.execute("rollback")
print("backward posting controls passed")
