"""Check a parameter-pinned group over single-row lookups in a lateral inner."""
import psycopg


def check(db):
    db.execute("begin")
    db.execute("create temporary table page_people(id int primary key, tag text, peer int)")
    db.execute("insert into page_people select i, (i % 9)::text, case when i % 5 <> 0 then i + 1 end from generate_series(1,256) g(i)")
    db.execute("create temporary table page_fact(id int primary key, owner_id int, ref int, kind int)")
    db.execute("insert into page_fact select i,i/4,i%256,i%2 from generate_series(4,1027) g(i) where (i/4)%7<>0")
    db.execute("create index on page_fact(owner_id,kind)")
    for table in ("page_people", "page_fact"):
        db.execute("analyze " + table)
    db.execute("set local enable_memoize = off")
    db.execute("set local enable_hashjoin = off")
    db.execute("set local enable_mergejoin = off")
    db.execute("set local enable_hashagg = off")
    db.execute("set local enable_bitmapscan = off")
    query = """
        select p.id, x.owner_id, x.fact
        from page_people p left join lateral (
            select f.owner_id, max(f.id) as fact
            from page_fact f
            join page_people d on d.id=f.ref
            join page_people e on e.id=d.peer
            where f.owner_id=p.id
            group by f.owner_id
            having sum(1000 / (f.id+1)) is not null
        ) x on true
    """
    page = " order by coalesce(p.tag, '') || 'x', p.id limit 20 offset 2"
    plan = db.execute("explain (verbose, format json) " + query + page).fetchone()[0][0]["Plan"]
    outer, inner = plan["Plans"][0]["Plans"]
    assert outer["Node Type"] == "Sort"
    assert inner["Strategy"] == "Sorted" and not inner.get("Group Key")
    lookup = inner["Plans"][0]
    for _ in range(2):
        assert lookup["Node Type"] == "Nested Loop" and lookup["Inner Unique"]
        lookup = lookup["Plans"][0]
    assert lookup["Node Type"] == "Index Scan"

    def facts(i):
        return [j for j in range(4*i, 4*i+4) if i % 7 and j % 256 % 5]

    def result(i):
        rows = facts(i)
        return (i, i, max(rows)) if rows else (i, None, None)

    ids = sorted(range(1, 257), key=lambda i: (i % 9, i))
    expected = [result(i) for i in ids[2:22]]
    assert db.execute(query + page).fetchall() == expected
    assert db.execute(query.replace("is not null", "< 0") + page).fetchall() == [(i, None, None) for i in ids[2:22]]
    assert db.execute(query + " where p.id<0" + page).fetchall() == []

    # The fourth group must raise, the eleventh is outside the page.
    ordered = " order by p.id limit 10"
    for field, replacement in [("f.id+1", "f.id-{}"), ("e.id=d.peer", "e.id=d.peer + 0 / (d.id-{})")]:
        late = query.replace(field, replacement.format(44))
        assert db.execute(late + ordered).fetchall() == [result(i) for i in range(1, 11)]
        db.execute("savepoint fault")
        try:
            db.execute(query.replace(field, replacement.format(16)) + ordered).fetchall()
        except psycopg.errors.DivisionByZero:
            db.execute("rollback to fault")
        else:
            raise AssertionError("expected an error in a requested group")

    # Each accepted row advances the sequence once, even after an
    # empty group. Leaving the page must not start another group.
    db.execute("create temporary sequence page_calls")
    acting = query.replace("max(f.id)", "max(nextval('page_calls'))")
    calls = 0
    counts = []
    for i in range(1, 11):
        current = facts(i)
        calls += len(current)
        counts.append((i, i, calls) if current else (i, None, None))
    assert db.execute(acting + ordered).fetchall() == counts
    assert db.execute("select last_value from page_calls").fetchone() == (calls,)

    # The lookup's volatile predicate must run only on matched rows.
    db.execute("create temporary sequence page_lookup")
    acting = query.replace("e.id=d.peer", "e.id=d.peer and nextval('page_lookup') + e.id > 0")
    assert db.execute(acting + ordered).fetchall() == [result(i) for i in range(1, 11)]
    assert db.execute("select last_value from page_lookup").fetchone() == (calls,)

    # A second key varying within one rescan can close a group in the
    # middle of the input. Until supported it must fail before execution.
    many = query.replace("group by f.owner_id", "group by f.owner_id, f.kind")
    db.execute("savepoint multi")
    try:
        rows = db.execute(many + ordered).fetchall()
    except psycopg.errors.FeatureNotSupported as exc:
        db.execute("rollback to multi")
        assert "D1018" in str(exc)
    else:
        values = []
        for i in range(1, 11):
            groups = [[j for j in facts(i) if j % 2 == kind] for kind in (0, 1)]
            values.extend([(i, i, max(g)) for g in groups if g] or [(i, None, None)])
        assert rows == values[:10]

    # Keep the sort above a multi-group lookup from the outset, also
    # when the protocol allows only a single choice of plan.
    two = many.replace(", x.fact", "").replace(", max(f.id) as fact", "")
    two = two.replace("sum(1000 / (f.id+1)) is not null", "count(1000 / (f.id+1)) > 0")

    def pairs(lower):
        rows = []
        for i in ids:
            if i >= lower:
                kinds = {j % 2 for j in facts(i)}
                rows.extend([(i, i)] * len(kinds) or [(i, None)])
        return rows[2:22]

    plan = db.execute("explain (format json) " + two + page).fetchone()[0][0]["Plan"]
    assert plan["Plans"][0]["Node Type"] == "Sort"
    assert db.execute(two + page, prepare=False).fetchall() == pairs(1)
    for mode, bounds in [("force_generic_plan", (1, 211)), ("force_custom_plan", (72,))]:
        db.execute("set local plan_cache_mode = " + mode)
        for lower in bounds:
            sql = two + " where p.id >= %s" + page
            assert db.execute(sql, (lower,), prepare=True).fetchall() == pairs(lower)
            assert db.execute("show plan_cache_mode").fetchone() == (mode,)
            assert db.execute("show enable_sort").fetchone() == ("on",)
    db.execute("set local enable_sort = off")
    assert db.execute(two + page, prepare=False).fetchall() == pairs(1)
    assert db.execute("show enable_sort").fetchone() == ("off",)
    db.execute("rollback")


if __name__ == "__main__":
    with psycopg.connect(autocommit=True) as conn:
        check(conn)
