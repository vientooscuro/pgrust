"""A sparse outer input may probe groups only with the original aggregate order."""
import psycopg

def walk(p):
    yield p
    for c in p.get("Plans", []):
        yield from walk(c)


def setup(db):
    db.execute("begin")
    db.execute("set local statement_timeout='4s'")
    db.execute("set local max_parallel_workers_per_gather=0")
    db.execute("set local enable_hashjoin=off")
    db.execute("set local random_page_cost=1.1")
    db.execute("set local enable_mergejoin=off")
    db.execute("set local enable_bitmapscan=off")
    db.execute("create temporary table owners (id int, active boolean)")
    db.execute("insert into owners select i, i%211=0 from generate_series(1,1600) g(i)")
    db.execute("insert into owners values (null,true),(1,true),(1,true),(1800,true)")
    db.execute("create temporary table roster (owner_id int, member_id int)")
    db.execute("create temporary table people (id int primary key, label text)")
    db.execute("insert into people select i, i::text from generate_series(1,180) g(i)")
    db.execute("insert into roster select i%1600+1, 192-i%192 from generate_series(6400,1,-1) g(i)")
    db.execute("create index roster_members on roster(owner_id, member_id)")
    for tbl in ("owners", "roster", "people"):
        db.execute(f"analyze {tbl}")


def query(expr="p.label", join="r.owner_id = a.id", having="", group="m.owner_id", ag=None):
    agg=ag or f"string_agg({expr},'|')"
    return f"""
        select a.id, r.names
        from owners a
        left join lateral (
            select {agg} as names, m.owner_id
            from roster m left join people p on p.id=m.member_id
            group by {group} {having}
        ) r on {join}
        where a.active order by a.id
    """


def explain(db, q):
    return db.execute(f"explain (format json) {q}").fetchone()[0][0]["Plan"]


def scans(db, q):
    return [n for n in walk(explain(db, q)) if n.get("Relation Name") == "roster"]


def probes(db, q):
    nodes = scans(db, q)
    assert len(nodes) == 1
    return bool(nodes[0].get("Index Cond"))


def check_array(db, first, expect_probe):
    q = query(ag="array_agg(p.id)").replace("join lateral", "join")
    db.execute("set local pgrust.gravity_unnest='off'")
    original = db.execute(q).fetchall()
    assert original[:2] == [(1, [first, 128, 128, None])] * 2
    assert original[-2:] == [(1800, None), (None, None)]
    db.execute("set local pgrust.gravity_unnest='contained'")
    if expect_probe:
        assert probes(db, q)
    assert db.execute(q).fetchall() == original


def verify(db, expect_probe):
    base = query()
    db.execute("set local pgrust.gravity_unnest='off'")
    baseline = scans(db, base)[0]
    assert baseline["Node Type"] == "Index Only Scan"
    assert not baseline.get("Index Cond")
    original = db.execute(base).fetchall()
    assert len(original) == 11
    assert original[0] == original[1] and original[0][0] == 1
    assert original[-2:] == [(1800, None), (None, None)]
    db.execute("set local pgrust.gravity_unnest='contained'")
    if expect_probe:
        assert probes(db, base), "filtered groups still read all index entries"
        keyed = scans(db, base)[0]
        for key in ("Index Name", "Scan Direction"):
            assert keyed[key] == baseline[key]
    assert db.execute(base).fetchall() == original

    # Physical row order deliberately disagrees with the composite index.
    # Updates, duplicate owners and missing keys must not disturb names.
    check_array(db, 64, expect_probe)
    db.execute("update roster set member_id=17 where owner_id=1 and member_id=64")
    check_array(db, 17, expect_probe)
    expr = "case when m.member_id is not null then coalesce('p'||p.label, 'guest') end"
    q = query(expr=expr)
    db.execute("set local pgrust.gravity_unnest='off'")
    reference = db.execute(q).fetchall()
    db.execute("set local pgrust.gravity_unnest='contained'")
    if expect_probe:
        assert probes(db, q)
    assert db.execute(q).fetchall() == reference
    db.execute("create temporary view secured with (security_barrier=true) as select owner_id,member_id from roster")
    assert not probes(db, base.replace("roster m", "secured m"))
    assert not probes(db, base.replace("a.active", "a.id is not null"))
    assert not probes(db, query(join="r.owner_id = a.id::bigint"))
    assert not probes(db, query(having="having count(*)>0"))
    assert not probes(db, query(group="m.owner_id, m.member_id"))
    assert not probes(db, query(ag="string_agg(p.label,'|' order by m.member_id desc)"))
    assert not probes(db, query(ag="string_agg(distinct p.label,'|')"))
    assert not probes(db, query(expr="random()::text"))
    db.execute("set local pgrust.gravity_unnest='strict'")
    assert not probes(db, base)
    counts = query(ag="count(*)")
    rows = db.execute(counts).fetchall()
    assert rows[:2] == [(1, 4), (1, 4)]
    assert rows[-2:] == [(1800, None), (None, None)]
    db.execute("set local pgrust.gravity_unnest='contained'")
    unsafe = query(expr="(1/(m.member_id-m.member_id))::text")
    assert not probes(db, unsafe)
    db.execute("savepoint division")
    try:
        db.execute(unsafe).fetchall()
    except psycopg.errors.FeatureNotSupported as e:
        assert "#530:" in str(e)
        db.execute("rollback to savepoint division")
    except psycopg.errors.DivisionByZero:
        db.execute("rollback to savepoint division")
    else:
        raise AssertionError("a matched aggregate must report division by zero")
    # If a scan or sort chooses the baseline order, the alternative
    # cannot switch to an index even when that would be cheaper.
    db.execute("set local enable_indexonlyscan=off")
    db.execute("set local random_page_cost=50")
    assert scans(db, base)[0]["Node Type"] == "Seq Scan"
    assert not probes(db, base)
    db.execute("drop index roster_members")
    assert not probes(db, base)


if __name__ == "__main__":
    with psycopg.connect(autocommit=True, prepare_threshold=None) as db:
        setup(db)
        verify(db, True)
        db.execute("rollback")
    print("Ordered grouped probe checks passed")
