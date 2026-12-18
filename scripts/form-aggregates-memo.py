"""A wide LEFT lookup should replay positive and empty index results."""
import psycopg


def nodes(plan):
    yield plan
    for child in plan.get("Plans", []):
        yield from nodes(child)


def check(db):
    db.execute("begin")
    db.execute("create temporary table labels(id int primary key, title text, state bool)")
    db.execute("""
        insert into labels
        select i, case when i <> 2 then i::text end, i % 2 = 1
        from generate_series(1, 20000) g(i)
    """)
    db.execute("create temporary table history(id int, ref int, shard int)")
    db.execute("""
        insert into history
        select i, case when i % 4 <> 3 then i % 4 end, case when i % 8 <> 6 then i % 2 end
        from generate_series(12000, 1, -1) g(i)
    """)
    db.execute("analyze labels")
    db.execute("analyze history")
    extra = ", ".join(f"h.id as c{i}" for i in range(32))
    query = f"""
        select h.id, h.ref, l.id, l.title, l.state, {extra}
        from history h left join labels l on l.id = h.ref
        order by h.id limit 50
    """

    def expected(i, delta=0):
        ref = i % 4 if i % 4 != 3 else None
        key = (ref + delta or None) if ref is not None else None
        return (i, ref, key, str(key) if key and key != 2 else None,
                bool(key % 2) if key else None, *([i] * 32))

    assert db.execute(query).fetchall() == [expected(i) for i in range(1, 51)]
    obj = db.execute("explain (analyze, timing off, format json) " + query).fetchone()[0][0]
    memo = next(n for n in nodes(obj["Plan"]) if n["Node Type"] == "Memoize")
    assert memo["Plans"][0]["Actual Loops"] == 4, memo
    assert memo["Cache Misses"] == 4 and memo["Cache Hits"] == 46

    # Reuse a prepared query, changing both the bound key expression
    # and which rows miss or return a NULL value.
    bound = query.replace("l.id = h.ref", "l.id = h.ref + %s::int")
    for delta in (0, 1, 0):
        assert db.execute(bound, (delta,), prepare=True).fetchall() == [
            expected(i, delta) for i in range(1, 51)
        ]

    db.execute("create temporary table pairs(id int, shard int, title text, primary key(id, shard))")
    db.execute("""
        insert into pairs select i, j, (i * 10 + j)::text
        from generate_series(1, 10000) g(i), generate_series(0, 1) h(j)
    """)
    db.execute("analyze pairs")
    multi = f"""
        select h.id, p.title, {extra}
        from history h left join pairs p on p.id = h.ref and p.shard = h.shard
        order by h.id limit 40 offset 7
    """
    assert db.execute(multi).fetchall() == [
        (i, {1: "11", 2: "20", 5: "11"}.get(i % 8), *([i] * 32)) for i in range(8, 48)
    ]
    db.execute("rollback")


if __name__ == "__main__":
    with psycopg.connect(autocommit=True) as db:
        check(db)
    print("shared lookup cache checks passed")
