"""A counted page of plain groups should stop its incremental sort's input."""
import psycopg


def nodes(plan):
    yield plan
    for child in plan.get("Plans", ()):
        yield from nodes(child)


def check(db):
    db.execute("begin")
    db.execute("create temporary table page_stream(person int, label text)")
    db.execute("""
        insert into page_stream
        select i / 12, case when i % 4 < 3 then (i % 4)::text end
        from generate_series(0, 4799) g(i)
        where i / 12 <> 300
    """)
    db.execute("insert into page_stream select 300, null from generate_series(1, 1200)")
    db.execute("insert into page_stream values (null, '1'), (null, '1'), (null, null)")
    db.execute("create index on page_stream(person)")
    db.execute("analyze page_stream")
    db.execute("set local enable_hashagg=off")
    db.execute("set local enable_seqscan=off")
    grouped = """
        select person, label from page_stream
        group by person, label order by person, label
    """
    projected = "select p.person, length(p.label) from (" + grouped + ") p"
    expected = [(i, label) for i in range(400)
                for label in (["0", "1", "2", None] if i != 300 else [None])]
    expected += [(None, "1"), (None, None)]
    # Include an offset crossing a very wide tied prefix, a short last
    # page with NULL keys, an exhausted input and an empty request.
    for count, offset in [(12, 3), (6, 1198), (5, 1596), (5, 1600), (0, 2)]:
        suffix = f" limit {count} offset {offset}"
        rows = expected[offset:offset + count]
        assert db.execute(grouped + suffix).fetchall() == rows, (count, offset)
        lengths = [(i, None if label is None else 1) for i, label in rows]
        assert db.execute(projected + suffix).fetchall() == lengths, (count, offset)

    # A backward scan starts with the NULL prefix.
    backward = """
        select person, label from page_stream group by person, label
        order by person desc nulls first, label desc nulls first limit 5
    """
    assert db.execute(backward).fetchall() == expected[-5:][::-1]

    # A HAVING or a predicate outside a subquery can reject early groups.
    having = """
        select person, label from page_stream
        group by person, label having count(*) > 3 order by person, label limit 2
    """
    assert db.execute(having).fetchall() == [(300, None)]
    # random() is in [0, 1), so the answer is fixed, but volatility
    # prevents moving this filter off the Group node into the scan.
    kept = """
        select person, label from page_stream
        group by person, label having person + floor(random())::int > 310
        order by person, label limit 2
    """
    assert db.execute(kept).fetchall() == [(311, "0"), (311, "1")]
    filtered = "select * from (" + grouped + " offset 0) p where person > 310 limit 2"
    assert db.execute(filtered).fetchall() == [(311, "0"), (311, "1")]

    # Count rows, not elapsed time. A handful of batches is sufficient.
    unique = "select distinct person, label from page_stream order by person, label"
    assert db.execute(unique + " limit 12 offset 3").fetchall() == expected[3:15]
    for query in [grouped, projected, unique]:
        plan = db.execute("explain (analyze, format json) " + query + " limit 12 offset 3").fetchone()[0][0]["Plan"]
        kinds = [n["Node Type"] for n in nodes(plan)]
        consumer = "Unique" if query == unique else "Group"
        assert "Incremental Sort" in kinds and consumer in kinds, kinds
        scan = next(n for n in nodes(plan) if n.get("Relation Name") == "page_stream")
        assert 0 < scan["Actual Rows"] < 512, (kinds, scan["Actual Rows"])
    db.execute("rollback")


if __name__ == "__main__":
    with psycopg.connect(autocommit=True) as conn:
        check(conn)
