"""Rebuild nested full sorts only after their owning lookup is requested."""
import psycopg


def check(db):
    db.execute("begin")
    db.execute("create temporary table page_owner(id int primary key, ref int)")
    db.execute("""
        insert into page_owner
        select i, case when i=3 then 1 when i=4 then null else i end
        from generate_series(1,256) g(i)
    """)
    db.execute("create temporary table page_fact(id int primary key, owner_id int, kind int)")
    db.execute("insert into page_fact select i,i/4,i%2 from generate_series(4,1027) g(i) where (i/4)%7<>0")
    db.execute("create index on page_fact(owner_id)")
    db.execute("analyze page_owner")
    db.execute("analyze page_fact")
    for flag in ("memoize", "hashjoin", "mergejoin", "hashagg", "bitmapscan", "material"):
        db.execute("set local enable_" + flag + " = off")
    query = """
        select p.id, z.id
        from page_owner p
        left join lateral (
            select c.id
            from page_owner c
            join lateral (
                select f.kind, max(f.id) as fact
                from page_fact f where f.owner_id=c.id
                group by f.kind
            ) a on true
            join page_fact v on v.id=a.fact
            left join lateral (
                select k.kind, max(k.id) as fact
                from page_fact k
                where k.owner_id=p.ref and 512/(k.id+1)>=0 and (k.owner_id%2=0 or k.kind=1)
                group by k.kind
                having count(1000/(k.id+1))>0
            ) b on b.kind=v.kind
            where c.id=p.ref and b.kind is null
            group by c.id
        ) z on true
    """
    page = " order by p.id limit 10"
    # No cached answer from one owner can leak into another or survive
    # a return to the first parameter after rescanning a different one.
    refs = [1, 2, 1, None, 5, 6, 7, 8, 9, 10]
    expected = [(i, r if r and r%7 and r%2 else None) for i,r in enumerate(refs, 1)]
    assert db.execute(query + page).fetchall() == expected
    reject = query.replace("))>0", "))<0")
    assert db.execute(reject + page).fetchall() == [(i, r if r and r%7 else None) for i,r in enumerate(refs, 1)]

    def fail_at(fact):
        return query.replace("512/(k.id+1)>=0", f"512/(k.id-{fact}) is not null")

    # The offending inner sort is beyond the page, below an empty
    # outer, or inside a branch whose own outer produces no rows.
    assert db.execute(fail_at(44) + page).fetchall() == expected
    assert db.execute(fail_at(8) + " where p.id<0" + page).fetchall() == []
    skipped = fail_at(8).replace("f.owner_id=c.id", "f.owner_id=c.id and f.owner_id<>2")
    assert db.execute(skipped + page).fetchall() == expected
    db.execute("savepoint fault")
    try:
        db.execute(fail_at(8) + page).fetchall()
    except psycopg.errors.DivisionByZero:
        db.execute("rollback to fault")
    else:
        raise AssertionError("a demanded full sort must report its error")

    # Repeated evaluation of volatile code is not a valid replacement
    # for rewinding a kept sort.
    db.execute("create temporary sequence page_calls")
    acting = query.replace("(k.owner_id%2=0 or k.kind=1)", "nextval('page_calls')>0")
    db.execute("savepoint calls")
    try:
        assert db.execute(acting + " order by p.id limit 2").fetchall() == [(1, None), (2, None)]
    except psycopg.errors.FeatureNotSupported as exc:
        db.execute("rollback to calls")
        assert "D1337" in str(exc) or "D1018" in str(exc)
        assert not db.execute("select is_called from page_calls").fetchone()[0]
    else:
        assert db.execute("select last_value from page_calls").fetchone() == (8,)
    db.execute("rollback")


if __name__ == "__main__":
    with psycopg.connect(autocommit=True) as conn:
        check(conn)
