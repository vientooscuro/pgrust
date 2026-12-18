"""A page ordered by a pure text expression should sort before optional lookups."""
import psycopg


def nodes(plan):
    yield plan
    for child in plan.get("Plans", ()):
        yield from nodes(child)


def sort_inputs(db, query):
    plan = db.execute("explain (format json) " + query).fetchone()[0][0]["Plan"]
    sort = next(n for n in nodes(plan) if n["Node Type"] == "Sort")
    return {n["Relation Name"] for n in nodes(sort) if "Relation Name" in n}


def check(db):
    db.execute("begin")
    db.execute("create temporary table order_people(id int primary key, kind text, surname text, given text)")
    db.execute("create temporary table order_label(id int primary key, label text)")
    db.execute("create temporary table order_facts(person int)")
    db.execute("""
        insert into order_people
        select i, case when i%3=0 then 'org' else 'person' end,
          case when i%4=0 then 'a' when i%4=1 then 'b' end,
          case when i%5=0 then 'c' else 'd' end
        from generate_series(1,2000) g(i)
    """)
    db.execute("insert into order_label select id, surname from order_people where id%7<>0")
    db.execute("insert into order_facts select i/3 from generate_series(3,6002) g(i) where (i/3)%7<>0")
    db.execute("create index on order_facts(person)")
    for table in ("order_people", "order_label", "order_facts"):
        db.execute("analyze " + table)
    facts = """
        left join lateral (
            select f.person, count(*) as n from order_facts f where f.person=p.id group by f.person
        ) x on true
    """
    sources = []
    for joined in (False, True):
        join = "left join order_label d on d.id=p.id" if joined else ""
        col = "d.label" if joined else "p.surname"
        label = f"case when p.kind='org' then p.given else coalesce({col}, '') || coalesce(p.given, '') end"
        query = f"select p.id,x.n,{label} as rendered from order_people p {join} {facts}"
        suffix = " order by rendered,p.id limit 12 offset 3"
        rows = []
        for i in range(1, 2001):
            given = "c" if i % 5 == 0 else "d"
            surname = ["a", "b", "", ""][i % 4]
            if joined and i % 7 == 0:
                surname = ""
            rows.append((i, 3 if i % 7 else None, given if i % 3 == 0 else surname + given))
        rows.sort(key=lambda r: (r[2], r[0]))
        assert db.execute(query + suffix).fetchall() == rows[3:15]
        missing = [r for r in rows if r[1] is None]
        assert db.execute(query + " where x.n is null" + suffix).fetchall() == missing[3:15]
        sources.append(sort_inputs(db, query + suffix))

    # A later filter can hide a raise. A volatile key may observe the
    # number of rows, so its sort must also stay above the join.
    base = "select p.id,x.n from order_people p " + facts + " where x.n is null order by "
    for key in ["random()", "case when 1 / (p.id - 1) > 0 then p.given else p.surname end"]:
        assert "order_facts" in sort_inputs(db, base + key + " limit 12")
    # A pure order cannot suppress volatile work in a later lookup.
    db.execute("create temporary sequence page_side_effect")
    volatile = facts.replace("count(*)", "count(nextval('page_side_effect'))")
    query = "select p.id,x.n from order_people p " + volatile
    assert "order_facts" in sort_inputs(db, query + " order by coalesce(p.surname, '') || p.given, p.id limit 12")
    assert sources == [{"order_people"}, {"order_people", "order_label"}], sources
    db.execute("rollback")


if __name__ == "__main__":
    with psycopg.connect(autocommit=True) as conn:
        check(conn)
