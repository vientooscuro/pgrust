"""The first merge's text cells must survive a second merge and every restore."""
from collections import Counter, defaultdict

import psycopg


def check(db):
    db.execute("begin")
    db.execute("create temporary table page_owner(id int primary key, name text)")
    db.execute("create temporary table page_tx(id int primary key, owner_id int, ref int)")
    db.execute("create temporary table page_doc(id int primary key, owner_id int, note text)")
    db.execute("alter table page_doc alter column note set storage external")
    db.execute("insert into page_owner select i, (i%5)::text from generate_series(1,4096) g(i)")
    db.execute("insert into page_tx select i, (i/2)*3+(i/2)%2, i%32 from generate_series(1,2700) g(i)")
    db.execute("""
        insert into page_doc
        select i, (i/2)*3+1, case when i%17<>0 then repeat(
            'value/' || i::text, case when i%13=0 then 700 else 65+i%23 end
        ) end
        from generate_series(1,2700) g(i) order by (i*733)%2701
    """)
    db.execute("create index on page_tx(owner_id)")
    db.execute("create index on page_doc(owner_id)")
    for table in ("page_owner", "page_tx", "page_doc"):
        db.execute("analyze " + table)
    db.execute("set local join_collapse_limit = 1")
    db.execute("set local enable_hashjoin = off")
    db.execute("set local enable_seqscan = off")
    query = """
        select p.id, d.id, d.note, t.id, t.ref
        from page_owner p
        left join page_doc d on d.owner_id=p.id
        left join page_tx t on t.owner_id=p.id
        where p.name in ('0','1') order by p.id
    """
    tx = defaultdict(list)
    docs = defaultdict(list)
    for i in range(1, 2701):
        tx[i//2*3+(i//2)%2].append((i, i%32))
        note = f"value/{i}" * (700 if i%13 == 0 else 65+i%23)
        docs[i//2*3+1].append((i, note if i%17 else None))

    def page(start, end):
        return [(i, *d, *t) for i in range(start, end) if i%5 < 2
                for d in docs[i] or [(None, None)] for t in tx[i] or [(None, None)]]

    first = page(1, 67)
    # Stop only at complete peer groups. The second page spans many
    # budget expansions and includes both restored and toasted values.
    db.execute("set local plan_cache_mode = force_generic_plan")
    for offset, rows in [(0, first), (len(first), page(67, 1001)), (0, first)]:
        actual = db.execute(query + " limit %s offset %s", (len(rows), offset), prepare=True)
        assert Counter(actual) == Counter(rows)
    explain = "explain (analyze, buffers, timing off, summary off, format json) "
    plan = db.execute(explain + query + " limit 48").fetchone()[0][0]["Plan"]
    second = plan["Plans"][0]
    assert second["Node Type"] == "Merge Join" and second["Join Type"] == "Left"
    earlier, tx_scan = second["Plans"]
    assert earlier["Node Type"] == "Merge Join" and earlier["Join Type"] == "Left"
    assert tx_scan["Node Type"] == "Index Scan"
    assert 0 < plan["Local Hit Blocks"] < 500, plan["Local Hit Blocks"]
    assert plan["Temp Written Blocks"] == 0
    db.execute("rollback")


if __name__ == "__main__":
    with psycopg.connect(autocommit=True) as conn:
        check(conn)
