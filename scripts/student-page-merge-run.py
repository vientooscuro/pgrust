"""A first page must not build a whole merge or a whole materialized lookup."""
from collections import Counter, defaultdict

import psycopg


def check(db):
    db.execute("begin")
    db.execute("create temporary table page_owner(id int primary key, name text not null)")
    db.execute("create temporary table page_tx(id int primary key, owner_id int, ref int)")
    db.execute("create temporary table page_doc(id int primary key, owner_id int, ref int, note text)")
    db.execute("insert into page_owner select i, (i%5)::text from generate_series(1,4096) g(i)")
    db.execute("insert into page_tx select i, (i/2)*3+(i/2)%2, i%32 from generate_series(1,2700) g(i)")
    db.execute("""
        insert into page_doc
        select i, (i/2)*3+1, case when i%17<>0 then i+1 end, repeat(i::text,40)
        from generate_series(1,2700) g(i)
    """)
    db.execute("create index on page_tx(owner_id)")
    db.execute("create index on page_doc(owner_id)")
    for table in ("page_owner", "page_tx", "page_doc"):
        db.execute("analyze " + table)
    db.execute("set local join_collapse_limit = 1")
    db.execute("set local enable_hashjoin = off")
    query = """
        select p.id, t.id, t.ref, d.id, d.note, l.name
        from page_owner p
        left join page_tx t on p.id=t.owner_id
        left join (page_doc d left join page_owner l on l.id=d.ref) on d.owner_id=p.id
        where p.name in ('0','1')
    """
    tx = defaultdict(list)
    docs = defaultdict(list)
    for i in range(1, 2701):
        tx[i//2*3+(i//2)%2].append((i, i%32))
        docs[i//2*3+1].append((i, str(i)*40, str((i+1)%5) if i%17 else None))

    # Page 1 includes complete peer groups through owner 66. Multiple
    # matches on both sides require restoring the saved inner positions.
    rows = [(i, *t, *d) for i in range(1, 67) if i%5 < 2
            for t in tx[i] or [(None, None)] for d in docs[i] or [(None, None, None)]]
    assert len(rows) == 48
    wrapped = query.replace("l.name", "l.name, u.name").replace(
        "t on p.id=t.owner_id",
        "t on p.id=t.owner_id left join page_owner u on u.id=t.ref",
    )
    expanded = [(*r, str(r[2]%5) if r[2] else None) for r in rows]
    for sql, expected, lookup_above in [
        (query + " limit 48", rows, False),
        (query + " order by p.id limit 48", rows, False),
        (wrapped + " limit 48", expanded, True),
    ]:
        assert Counter(db.execute(sql)) == Counter(expected)
        explain = "explain (analyze, buffers, timing off, summary off, format json) "
        plan = db.execute(explain + sql).fetchone()[0][0]["Plan"]
        merge = plan["Plans"][0]
        assert merge["Node Type"] == "Merge Join" and merge["Join Type"] == "Left"
        first, material = merge["Plans"]
        if lookup_above:
            assert first["Node Type"] == "Nested Loop" and first["Inner Unique"]
            first = first["Plans"][0]
        assert first["Node Type"] == "Merge Join" and material["Node Type"] == "Materialize"
        lookup = material["Plans"][0]
        assert lookup["Node Type"] == "Nested Loop" and lookup["Inner Unique"]
        assert 0 < plan["Local Hit Blocks"] < 500, plan["Local Hit Blocks"]

    # A lookup error reached only by read-ahead must remain deferred.
    def fault(i):
        return query.replace("l.id=d.ref", f"l.id=d.ref and 100/(l.id-{i}) < 1000") + " order by p.id limit 48"

    assert Counter(db.execute(fault(54))) == Counter(rows)
    db.execute("savepoint visible")
    try:
        db.execute(fault(11)).fetchall()
    except psycopg.errors.DivisionByZero:
        db.execute("rollback to visible")
    else:
        raise AssertionError("expected a visible error in the lookup")

    # PG fetches through the first unmatched document for owner 67.
    # Two NULL references among those 44 rows skip the lookup entirely.
    db.execute("create temporary sequence merge_lookup_calls")
    acting = query.replace("l.id=d.ref", "l.id=d.ref and nextval('merge_lookup_calls') + l.id > 0")
    db.execute("savepoint act")
    try:
        assert Counter(db.execute(acting + " order by p.id limit 48")) == Counter(rows)
    except psycopg.errors.FeatureNotSupported:
        db.execute("rollback to act")
        assert not db.execute("select is_called from merge_lookup_calls").fetchone()[0]
    else:
        assert db.execute("select last_value from merge_lookup_calls").fetchone() == (42,)
    db.execute("rollback")


if __name__ == "__main__":
    with psycopg.connect(autocommit=True) as conn:
        check(conn)
