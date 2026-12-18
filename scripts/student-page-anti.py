"""A correlated anti lookup inside a lateral union reads a fresh key on each call."""
import psycopg


def nodes(p):
    yield p
    for c in p.get("Plans", ()):
        yield from nodes(c)


def check(db):
    db.execute("begin")
    db.execute("set local statement_timeout='4s'")
    db.execute("create temp table parent(id int)")
    db.execute("create temp table child(id int primary key, parent_id int, gone bool, kind int)")
    db.execute("create index child_parent on child(parent_id)")
    db.execute("create temp table visit(child_id int, person int, stamp int)")
    db.execute("create index visit_child on visit(child_id, stamp, person)")
    db.execute("create temp table role_row(person int, tag text, product int)")
    db.execute("insert into parent select i from generate_series(1, 17) g(i)")
    db.execute("insert into child select i*4+j, i, j=4, 1+j%2 from generate_series(1, 500) g(i), generate_series(1, 4) k(j)")
    db.execute("""
        insert into visit
        select c.id, case when c.parent_id%3=0 and j=2 then 18 else j end, case when j%2=0 then j end
        from child c, generate_series(1, 15) g(j)
    """)
    db.execute("""
        insert into role_row select case when j<>4 then j end,
               case when j%2=0 then 'one' else 'two' end, i
        from generate_series(1, 18) g(i), generate_series(1, 4) k(j)
    """)
    for t in ('parent', 'role_row', 'child', 'visit'):
        db.execute("analyze "+t)
    # Include repeated and NULL parameters without changing the lookup path.
    db.execute("insert into parent values (1), (5), (null)")
    q = """
        select p.id, b.person, b.tag
        from parent p
        cross join lateral (
            select r.person, r.tag from role_row r
            where {gate}r.product=p.id and not exists (
                select 1 from child c join visit v on v.child_id=c.id and v.stamp is not null
                where c.parent_id=p.id and not c.gone and v.person=r.person
                and r.tag=case when c.kind=1 then 'one' else 'two' end
            )
            union all
            select p.id, 'none'::text where p.id%5=0
        ) b
        order by p.id, b.tag, b.person limit 50
    """

    def expected(gated):
        rows = []
        for i in sorted([1, 5, *range(1, 18)]):
            if not gated or i%4:
                rows.extend([(i, 1, 'two'), (i, 3, 'two'), (i, None, 'one')])
                if not i%3:
                    rows.append((i, 2, 'one'))
            if not i%5:
                rows.append((i, i, 'none'))
        return sorted(rows, key=lambda r:(r[0], r[2], r[1] is None, r[1]))[:50]

    for bitmap in (True, False):
        db.execute("set local enable_bitmapscan=" + ("on" if bitmap else "off"))
        for gated in (True, False):
            sql = q.format(gate="p.id%4<>0 and " if gated else "")
            explain = "explain (analyze, timing off, summary off, format json) "
            p = db.execute(explain + sql).fetchone()[0][0]["Plan"]
            assert any(n.get("Join Type") == ("Anti" if gated else "Right Anti") for n in nodes(p))
            assert db.execute(sql).fetchall() == expected(gated)

    # A false outer gate must suppress work that can raise in the child.
    guarded = q.replace("v.person=r.person", "v.person=r.person/(p.id%4)")
    db.execute(guarded.format(gate="p.id%4<>0 and ")).fetchall()
    db.execute("savepoint allow_error")
    try:
        db.execute(guarded.format(gate="p.id%4=0 and ")).fetchall()
    except psycopg.errors.DivisionByZero:
        db.execute("rollback to savepoint allow_error")
    else:
        raise AssertionError("the true gate hid a matching division by zero")
    # Repeated outer keys make Memoize attractive above the union.
    # A more selective visit lookup may also invite an inner Material.
    db.execute("update visit set stamp=null where (child_id/4)%3=0 and stamp is not null")
    db.execute("analyze visit")
    db.execute("analyze parent")
    for memo in (True, False):
        db.execute("set local enable_memoize=" + ("on" if memo else "off"))
        for bitmap in (True, False):
            db.execute("set local enable_bitmapscan=" + ("on" if bitmap else "off"))
            sql = q.format(gate="p.id%4<>0 and ")
            assert db.execute(sql).fetchall() == expected(True)
    db.execute("rollback")


if __name__ == "__main__":
    with psycopg.connect(autocommit=True) as db:
        check(db)
