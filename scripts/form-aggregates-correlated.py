"""A composite bitmap narrows a complete correlated equality scan."""
import psycopg


def scan(db, query):
    def walk(node):
        yield node
        for child in node.get("Plans", []):
            yield from walk(child)
    plan = db.execute("explain (format json) " + query).fetchone()[0][0]["Plan"]
    return [(n["Node Type"], n.get("Index Name", "")) for n in walk(plan)
            if n["Node Type"] in ("Index Scan","Index Only Scan","Bitmap Heap Scan","Bitmap Index Scan","Seq Scan")]


def check(db):
    db.execute("begin")
    db.execute("set local statement_timeout='4s'")
    db.execute("""
        create temporary table spread_fk as
        select i as id, i/38 + i*91%601 as k,
               case when i%199=0 then 9 else i%5 end as status,
               case when i%13=1 then i%3=1 end as dropped,
               repeat('m',165) as payload
        from generate_series(0,29999) s(i)
    """)
    db.execute("create index fk_key on spread_fk(k)")
    db.execute("create index fk_status on spread_fk(k,status)")
    db.execute("analyze spread_fk")
    keys=(552,650,702,0,None,650)
    source = "(values (1,552),(2,650),(3,702),(4,0),(5,null),(6,650)) f(n,k)"
    def query(stat, expr="count(*)", suffix="", pred="and (dropped is null or not dropped)"):
        return f"""
            select n,(select {expr} from spread_fk c
                      where c.k=f.k and status in ({stat}) {pred} {suffix})
            from {source} order by n
        """
    def expected(tags):
        def rows(k):
            return (i for i in range(30000) if i//38+i*91%601==k
                    and (9 if i%199==0 else i%5) in tags and (i%13!=1 or i%3!=1))
        return [(n,sum(1 for _ in rows(k))) for n,k in enumerate(keys,1)]

    wide = query("1,2,3")
    rare = query("9")
    ordered = query("1,2,3","id","order by id limit 1")
    limited = query("1,2,3","id","limit 1")
    covered = query("1,2,3",pred="")
    # A fully consumed correlated count has a choice of two paths.
    # Neither a one-row lookup nor a page query earns its bitmap discount.
    prefix = [("Index Scan", "fk_key")]
    assert scan(db,rare) == [("Index Scan", "fk_status")]
    assert db.execute(rare).fetchall() == expected({9})
    for q in (ordered,limited,covered,query("1,2,3","array_agg(id)"),
              query("1,2,3","count(*) filter (where id>0)"),query("1,2,3","count(id+1)")):
        assert scan(db,q) == prefix
    answer = expected({1,2,3})
    assert db.execute(wide).fetchall() == answer
    db.execute("set local enable_bitmapscan=off")
    assert scan(db,wide) == prefix
    assert db.execute(wide).fetchall() == answer
    db.execute("set local enable_bitmapscan=on")
    shape = scan(db,wide)
    assert shape == [("Bitmap Heap Scan", ""),("Bitmap Index Scan", "fk_status")], shape
    for expr in ("count(id)", "count(1)"):
        q = query("1,2,3",expr)
        assert scan(db,q)==shape
        assert db.execute(q).fetchall()==answer
    db.execute("drop index fk_key")
    assert scan(db,wide) == [("Index Scan", "fk_status")]
    assert db.execute(wide).fetchall() == answer
    db.execute("rollback")


with psycopg.connect(autocommit=True,prepare_threshold=None) as db:
    check(db)
print("correlated bitmap costs passed")
