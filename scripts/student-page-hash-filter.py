"""A post-join filter must not turn a rejected match into a NULL fill."""
import psycopg


def nodes(p):
    yield p
    for c in p.get("Plans", ()):
        yield from nodes(c)


def check(db):
    db.execute("begin")
    db.execute("set local enable_nestloop=off")
    db.execute("set local enable_mergejoin=off")
    db.execute("create temp table fact(id int, k int)")
    db.execute("insert into fact select i, case when i%37<>0 then i%277 end from generate_series(1,5000) g(i)")
    db.execute("create temp table dimension(k int primary key, tag text, a text, b text)")
    db.execute("""
        insert into dimension
        select i, case when i%2=0 then 'a' else 'b' end,
            case when i%11<>0 then repeat('x', case when i%7=0 then 8000 else i end)
                || case when i%17=0 then 'Hit' else 'y' end end,
            case when i%19=0 then 'hiT' end
        from generate_series(1,257) g(i)
    """)
    db.execute("analyze fact")
    db.execute("analyze dimension")
    base = " from fact f left join dimension d on d.k=f.k "
    title = """case when f.k is not null then case when d.tag='a' then d.a
                when d.tag='b' then coalesce(d.a,'') || coalesce(' '||d.b,'')
                else 'HIT' end end"""
    query = "select f.id, d.k" + base + "where lower(" + title + ") like '%hit%'"
    expected = []
    for i in range(1,5001):
        k = i % 277
        if i % 37 == 0:
            continue
        if not 1 <= k <= 257:
            expected.append((i,None))
        elif k % 17 == 0 and k % 11 != 0 or k % 2 == 1 and k % 19 == 0:
            expected.append((i,k))
    db.execute("set local join_collapse_limit=1")
    db.execute("create temp table info(k int primary key, label int)")
    db.execute("insert into info select i, i from generate_series(1,257) g(i)")
    db.execute("analyze info")

    def lookups(q, count):
        for i in range(count):
            join = f" left join lateral (select label from info where k=d.k limit 1) t{i} on true "
            q = q.replace("select f.id,",f"select f.id, t{i}.label,",1).replace(" where lower(", join + "where lower(",1)
        return q

    # One or four lateral lookups exercise separate or shared paths
    # for matches and NULL fills while retaining a serial probe.
    for count in (1, 4):
        q = lookups(query, count)
        want = [(i,) + (k,) * (count+1) for i, k in expected]
        assert db.execute(q).fetchall() == want
    plan = db.execute("explain (analyze,timing off,summary off,format json) " + q).fetchone()[0][0]["Plan"]
    assert any(n["Node Type"] == "Hash Join" and n["Join Type"] == "Left"
               and "Filter" in n for n in nodes(plan))
    db.execute("declare chk cursor for " + q)
    seen = []
    while rows := db.execute("fetch 23 from chk").fetchall():
        seen.extend(rows)
    db.execute("close chk")
    assert seen == want

    # Different records with the same key can disagree.
    db.execute("create temp table alternatives as select * from dimension")
    db.execute("insert into alternatives select k, 'a', 'hiT', null from dimension where k%11=0")
    db.execute("analyze alternatives")
    duplicate = lookups(query.replace("join dimension", "join alternatives"), 4)
    extra = [(i,i%277) for i in range(1,5001) if i%37 and 1<=i%277<=257 and (i%277)%11==0]
    assert db.execute(duplicate).fetchall() == [(i,) + (k,) * 5 for i, k in sorted(expected + extra)]

    # Four original payload columns plus the extras reach the last
    # available bit and then consume one or both of the verdict bits.
    extras = [f"case when k%3<>{i%3} then k+{i} end as c{i}" for i in range(28)]
    db.execute("create temp table wide as select *, " + ", ".join(extras) + " from dimension")
    db.execute("analyze wide")
    for width in (26, 27, 28):
        cols = ", ".join(f"d.c{i}" for i in range(width))
        raw = query.replace("join dimension", "join wide").replace("select f.id, d.k", "select f.id, d.k, " + cols)
        got = db.execute(lookups(raw, 1)).fetchall()
        assert got == [(i, k, k) + tuple(k+j if k and k%3 != j%3 else None for j in range(width)) for i, k in expected]

    # A different outer column or a volatile expression may vary at each match.
    tests = "select f.id, d.k" + base + "where lower(case when f.k is not null then " + \
        "case when {} then 'HIT' else coalesce(d.tag,'') end end) like '%hit%'"
    assert db.execute(lookups(tests.format("f.id=18"), 1)).fetchall() == [(18,18,18)]
    db.execute("create temp sequence calls")
    db.execute(lookups(tests.format("nextval('calls')%2=0"), 1)).fetchall()
    assert db.execute("select last_value from calls").fetchone()[0] == 5000 - 5000//37

    # An unused build row cannot raise. Once reached, a failing test must raise.
    db.execute("insert into dimension values (999,'a','x','y')")
    bad = lookups(tests.format("d.k=999 and 1/(d.k-999)=1"), 1)
    assert db.execute(bad).fetchall() == []
    db.execute("savepoint fresh")
    db.execute("insert into fact values(5001,999)")
    try:
        db.execute(bad).fetchall()
        raise AssertionError("expected the matched row to raise")
    except psycopg.errors.DivisionByZero:
        db.execute("rollback to savepoint fresh")

    db.execute("update dimension set a='HIT' where k=2")
    extra = [(i,2) for i in range(1,5001) if i%37 and i%277==2]
    assert db.execute(q).fetchall() == [(i,) + (k,) * 5 for i, k in sorted(expected + extra)]
    db.execute("rollback")


if __name__ == "__main__":
    with psycopg.connect(autocommit=True) as db:
        check(db)
