"""Repeated parameterized index probes over identical and distinct time spans."""
import psycopg


def check(db):
    db.execute("begin")
    db.execute("set local timezone='UTC'")
    db.execute("set local enable_bitmapscan=off")
    db.execute("set local enable_seqscan=off")
    db.execute("set local enable_hashjoin=off")
    db.execute("set local enable_mergejoin=off")
    db.execute("create temporary table probe_owner (k integer primary key)")
    db.execute("create temporary table probe_event (k integer, moment timestamptz, id integer, payload text)")
    db.execute("insert into probe_owner select i from generate_series(1,12) g(i)")
    db.execute("""
        insert into probe_event
        select i%256+1, case when i%19<>0 then timestamptz '2022-01-01 00:00+00'+ i * interval '2 hours' end,
               i, repeat('x', i%190)
        from generate_series(1,12000) s(i)
    """)
    db.execute("create index on probe_event(k)")
    db.execute("analyze probe_owner")
    db.execute("analyze probe_event")

    def union(years):
        arms = []
        # Keep the arm-specific comparison after both time predicates in
        # cost order, without changing or overflowing the integer key.
        for tag, y in enumerate(years):
            arms.append(f"""
                select {tag} as kind, e.id, e.payload from probe_event e
                where e.k=o.k and e.moment is not null
                and date_part('year', e.moment + interval '3 hours')={y}::float8
                and date_part('month', e.moment + interval '3 hours')=1::float8
                and e.id+0+0+0 <> {-tag}
            """)
        return "select o.k, a.kind, a.id, a.payload from probe_owner o cross join lateral (" + \
               " union all ".join(arms) + ") a order by o.k, a.kind, a.id"

    def blocks(years):
        q = "explain (analyze, buffers, timing off, summary off, format json) " + union(years)
        plan = db.execute(q).fetchone()[0][0]["Plan"]
        def walk(n):
            yield n
            for p in n.get("Plans",[]):
                yield from walk(p)
        assert sum(n["Node Type"] == "Index Scan" and n.get("Relation Name") == "probe_event" for n in walk(plan)) == len(years)
        return plan["Local Hit Blocks"]

    empty = (2028,)*4
    base = blocks(empty[:1])
    probes = blocks(empty)
    assert db.execute(union(empty),prepare=True).fetchall()==[]
    db.execute("insert into probe_event values (1,'2028-01-12',-1,'first'),(3,'2028-01-13',-2,'third')")
    got=db.execute(union(empty),prepare=True).fetchall()
    assert got==[(k,tag,id_,payload) for k,id_,payload in ((1,-1,'first'),(3,-2,'third')) for tag in range(4) if id_!=-tag]
    mixed = union((2029, 2028, 2029, 2028))
    assert db.execute(mixed).fetchall()==[r for r in got if r[1] in (1,3)]
    # The same portal text with different parameters must not retain
    # either the last binding or another arm's interval.
    dynamic = union((2028, 2028)).replace("2028::float8", "%s::float8")
    for mode in ("force_custom_plan", "force_generic_plan"):
        db.execute("set local plan_cache_mode=" + mode)
        for years in ((2029, 2028), (2028, 2029), (2029, 2028)):
            result = db.execute(dynamic, years, prepare=True).fetchall()
            assert result == [r for r in got if r[1] < 2 and years[r[1]] == 2028]
    shifted = union((2028, 2028)).replace("e.moment + interval '3 hours'", "e.moment - interval '8760 hours'", 2)
    assert db.execute(shifted).fetchall() == [r for r in got if r[1] == 1]

    # Earlier volatile quals still observe rejected rows. A later error
    # must surface if the first arm's extra predicate dropped a candidate.
    db.execute("create temporary sequence probe_seen")
    late = union((2029, 2029))
    prefix, suffix = late.split(" union all ")
    suffix = suffix.replace("e.k=o.k and", "e.k=o.k and nextval('probe_seen')>0 and")
    assert db.execute(prefix + " union all " + suffix).fetchall() == []
    assert db.execute("select currval('probe_seen')").fetchone()[0] > 100

    throwing = union((2028, 2028)).replace("e.id+0+0+0 <> 0", "e.id+0+0+0 > 50000")
    throwing = throwing.replace("e.id+0+0+0 <> -1", "100/(e.id+1) > 0")
    db.execute("savepoint arm_error")
    try:
        db.execute(throwing).fetchall()
    except psycopg.errors.DivisionByZero:
        db.execute("rollback to arm_error")
    else:
        raise AssertionError("an earlier miss must not hide a later arm's error")

    # A partial index cannot prove absence for a full probe. Execute
    # the same prepared query across DDL, a write and its rollback.
    db.execute("savepoint alternate_index")
    db.execute("create index probe_partial on probe_event(k) where id+0+0+0>50000")
    partial = union((2028, 2028)).replace("e.id+0+0+0 <> 0", "e.id+0+0+0 > 50000")
    assert any("probe_partial" in row[0] for row in db.execute("explain " + partial))
    assert db.execute(partial).fetchall() == [r for r in got if r[1] == 1]
    db.execute("insert into probe_event values (4,'2028-01-14',-6,'extra')")
    assert db.execute(union(empty),prepare=True).fetchall() == got + [
        (4,tag,-6,'extra') for tag in range(4)
    ]
    db.execute("rollback to alternate_index")
    assert db.execute(union(empty),prepare=True).fetchall() == got

    # Interleave two open portals on opposite sides of a write.
    streaming = union(empty).rsplit(" order by ", 1)[0]
    db.execute("declare probe_a no scroll cursor for " + streaming)
    a = db.execute("fetch forward 1 from probe_a").fetchall()
    db.execute("insert into probe_event values (7,'2028-01-14',-6,'new')")
    db.execute("declare probe_b no scroll cursor for " + streaming)
    b = db.execute("fetch forward 1 from probe_b").fetchall()
    a.extend(db.execute("fetch all from probe_a").fetchall())
    b.extend(db.execute("fetch all from probe_b").fetchall())
    assert sorted(a) == got
    assert sorted(b) == got + [(7,tag,-6,'new') for tag in range(4)]
    db.execute("close probe_a")
    db.execute("close probe_b")
    # Alternate an early stop partway through a nonempty walk with
    # the same known miss. Neither its pin nor its buffered rows survive.
    db.execute("set local enable_memoize=off")
    db.execute("""
        insert into probe_event select 1, '2028-01-17', i, 'many'
        from generate_series(20000,21000) s(i)
    """)
    alternating = db.execute("""
        select o.i, t.k from (values (1,2),(2,1),(3,2),(4,null),(5,1),(6,2),(7,3)) as o(i, k)
        left join lateral (
            select e.k from probe_event e where e.k=o.k
            and date_part('year', e.moment + interval '3 hours')=2028::float8
            limit 1
        ) as t on true order by o.i
    """).fetchall()
    assert alternating == list(enumerate((None,1,None,None,1,None,3),1))
    assert 0 < base and probes < 2*base, (base, probes)
    db.execute("rollback")


if __name__=="__main__":
    with psycopg.connect(autocommit=True) as db:
        check(db)
