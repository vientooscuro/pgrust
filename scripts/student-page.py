"""Grouped pages can ignore an unused non-unique right subtree of a left join."""
import psycopg


def scans(node):
    if "Relation Name" in node:
        yield node["Relation Name"]
    for child in node.get("Plans", ()):
        yield from scans(child)


def check(db):
    db.execute("begin")
    db.execute("create temporary table people(id int primary key, label text)")
    db.execute("create temporary table registrations(person int, course int)")
    db.execute("create temporary table lessons(id int primary key, course int)")
    db.execute("create temporary table activity(person int, lesson int)")
    db.execute("insert into people select i, i::text from generate_series(1, 80) g(i)")
    db.execute("insert into registrations select i, i from generate_series(1, 79) g(i)")
    db.execute("insert into lessons select i, i from generate_series(1, 80) g(i)")
    db.execute("""
        insert into activity
        select i, i from generate_series(1, 80) g(i), generate_series(1, 5) copies(j)
        where i % 2 = 0
    """)
    db.execute("insert into activity values (null, 1), (1, null)")
    source = """
        from people p join registrations r on r.person = p.id
        left join (activity a join lessons l on a.lesson = l.id)
            on a.person = p.id and l.course = r.course
        left join (
            select b.person, n.amount
            from activity b
            join lessons t on b.lesson = t.id
            left join lateral (
                select count(*) as amount from activity x
                where x.person = b.person group by x.person
            ) n on true
        ) k on k.person = p.id
    """
    # Both optional filters vanish for the first page. Interleave real
    # filters to guard against dropping a needed branch after pull-up.
    query = "select p.id, p.label " + source + """
        where (%s::int is null or a.lesson >= %s)
          and (%s::int is null or k.amount >= %s)
        group by p.id, p.label order by p.id limit 12 offset 2
    """
    for lesson, amount in [(None, None), (10, None), (None, 5), (None, 6)]:
        params = (lesson, lesson, amount, amount)
        result = db.execute(query, params, prepare=False).fetchall()
        expected = [(i, str(i)) for i in range(1, 80)
                    if (lesson is None or (i % 2 == 0 and i >= lesson))
                    and (amount is None or (i % 2 == 0 and amount <= 5))]
        assert result == expected[2:14], (lesson, amount, result)

    # Multiplicities are visible to an aggregate, including NULL expansion.
    counted = "select p.id, count(*) " + source + " where p.id < 3 group by p.id order by p.id"
    assert db.execute(counted).fetchall() == [(1, 1), (2, 25)]
    # A sibling LATERAL still uses the join after alias flattening, even
    # though no column from it appears directly in the grouped target.
    optional = """
        from people p left join (activity a join lessons l on l.id = a.lesson)
        on a.person = p.id
    """
    lateral = "select p.id, used.n " + optional + """
        left join lateral (
            select count(*) as n from registrations r where r.course = a.lesson
        ) used on true
        group by p.id, used.n order by p.id limit 3
    """
    assert db.execute(lateral).fetchall() == [(1, 0), (2, 1), (3, 0)]
    missing = "select p.id " + optional + " where a.person is null group by p.id order by p.id limit 3"
    assert db.execute(missing).fetchall() == [(1,), (3,), (5,)]

    # Even a non-correlated subquery can contain a volatile function.
    # This one becomes an InitPlan parameter before join removal.
    db.execute("create temporary sequence grouped_calls")
    for test in ("nextval('grouped_calls')", "(select nextval('grouped_calls'))", "10 / (l.id - 2)"):
        nontrivial = "select p.id " + optional + " and " + test + " > 0 group by p.id"
        guarded = db.execute("explain (format json) " + nontrivial).fetchone()[0][0]["Plan"]
        assert "lessons" in set(scans(guarded)), test

    # Ordered and distinct counts also invoke comparison code.
    for argument in ("distinct x.person", "x.person order by x.course"):
        compared = f"""
            select p.id from people p
            left join (activity a left join lateral (
                select count({argument}) n from registrations x
                where x.person = a.person group by x.person
            ) n on true) on a.person = p.id and n.n > 0
            group by p.id
        """
        guarded = db.execute("explain (format json) " + compared).fetchone()[0][0]["Plan"]
        assert "registrations" in set(scans(guarded)), argument

    plan = db.execute("explain (format json) " + query, (None,) * 4).fetchone()[0][0]["Plan"]
    assert set(scans(plan)) == {"people", "registrations"}, list(scans(plan))
    db.execute("rollback")


if __name__ == "__main__":
    with psycopg.connect(autocommit=True) as conn:
        check(conn)
