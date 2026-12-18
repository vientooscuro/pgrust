"""A counted merge can pull through single-row indexed lookups on either side."""
import psycopg


def nodes(plan):
    yield plan
    for child in plan.get("Plans", ()):
        yield from nodes(child)


def hits(db, query):
    plan = db.execute("explain (analyze, buffers, format json) " + query).fetchone()[0][0]["Plan"]
    kinds = [n["Node Type"] for n in nodes(plan)]
    assert "Merge Join" in kinds and "Nested Loop" in kinds, kinds
    return plan["Local Hit Blocks"]


def check(db):
    db.execute("begin")
    db.execute("create temporary table page_people(id int primary key, email int, phone int, telegram int)")
    db.execute("create temporary table page_ways(id int primary key, content text)")
    db.execute("create temporary table page_tx(id int primary key, person int, request int)")
    db.execute("create temporary table page_request(id int primary key, cancel int)")
    db.execute("""
        insert into page_people
        select i, i, case when i % 17 <> 0 then i % 50 + 1 end, i % 8 + 1
        from generate_series(1, 8000) g(i)
    """)
    # Scatter the index keys over the heap. Include missing rows and
    # non-inline values that a growing merge run must keep intact.
    db.execute("""
        insert into page_ways
        select k, repeat(k::text || '/', 40)
        from (select (i * 277) % 10000 + 1 as k from generate_series(1, 10000) g(i)) keys
        where k % 101 <> 0
    """)
    db.execute("insert into page_tx select i, i / 3 + 1, i from generate_series(0, 11999) g(i)")
    db.execute("insert into page_request select i, case when i % 4 < 2 then 1 end from generate_series(0, 11999) g(i)")
    db.execute("create index on page_people(email)")
    db.execute("create index on page_tx(person)")
    for table in ("page_people", "page_ways", "page_tx", "page_request"):
        db.execute("analyze " + table)
    db.execute("set local join_collapse_limit=1")
    db.execute("set local enable_hashjoin=off")
    db.execute("set local enable_seqscan=off")
    projected = """
        select p.id, w1.content, w2.content, w3.content from page_people p
        left join page_ways w1 on p.email=w1.id
        left join page_ways w2 on p.phone=w2.id
        left join page_ways w3 on p.telegram=w3.id
        order by p.email
    """
    semi = """
        select p.id from page_people p where exists(
            select 1 from page_tx t left join page_request r on r.id=t.request
            where r.cancel is null and t.person=p.id
        ) order by p.id limit 50
    """

    def text(i):
        return f"{i}/" * 40 if i % 101 else None

    expected = [(i, text(i), text(i % 50 + 1) if i % 17 else None, text(i % 8 + 1))
                for i in range(4, 1004)]
    assert db.execute(projected + " limit 1000 offset 3").fetchall() == expected
    page = [(i,) for i in range(1, 51)]
    assert db.execute(semi).fetchall() == page
    blocks = [hits(db, query) for query in (projected + " limit 50", semi)]
    assert all(0 < n < 1500 for n in blocks), blocks

    # A pull may read ahead, but can expose an error only when the
    # reader requests the failing row, even inside the nested lookup.
    for clause, var, late in [("r.cancel is null", "t.person", 60), ("r.id=t.request", "r.id", 154)]:
        def divide(denom):
            return semi.replace(clause, f"{clause} and 100 / ({var} - {denom}) < 1000")

        assert db.execute(divide(late)).fetchall() == page
        db.execute("savepoint visible_error")
        try:
            db.execute(divide(2)).fetchall()
        except psycopg.errors.DivisionByZero:
            db.execute("rollback to visible_error")
        else:
            raise AssertionError("expected a visible error within the page")

    # Speculative lookup must never advance a sequence. PGRust can also
    # reject this shape until it can pull the nested input one row at a time.
    db.execute("create temporary sequence lookup_calls")
    db.execute("savepoint calls")
    acting = semi.replace("r.id=t.request", "r.id=t.request and nextval('lookup_calls') > 0")
    try:
        assert db.execute(acting).fetchall() == page
    except psycopg.errors.FeatureNotSupported:
        db.execute("rollback to calls")
        assert not db.execute("select is_called from lookup_calls").fetchone()[0]
    else:
        assert db.execute("select last_value from lookup_calls").fetchone()[0] == 148
    db.execute("rollback")


if __name__ == "__main__":
    with psycopg.connect(autocommit=True) as conn:
        check(conn)
