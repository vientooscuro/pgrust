"""Check the input of a paged sort on conditional integer priorities."""
import psycopg


def tree(plan):
    yield plan
    for child in plan.get("Plans", []):
        yield from tree(child)


def check(db):
    db.execute("begin")
    try:
        db.execute("create temporary table events(id int primary key, team int, status int, person int)")
        db.execute("create temporary table teams(id int primary key, name text, kind int)")
        db.execute("create temporary table people(id int primary key, label text)")
        db.execute("insert into teams select i, case when i < 12 then 'a' end, i % 2 from generate_series(1, 40) i")
        db.execute("insert into people select i, i::text from generate_series(1, 3000) i")
        db.execute("insert into events select i, i % 40 + 1, i % 7, i % 3001 from generate_series(1, 12000) i")
        for name in ("events", "teams", "people"):
            db.execute(f"analyze {name}")

        def sort_inputs(q):
            p = db.execute("explain (format json) " + q).fetchone()[0][0]["Plan"]
            sort = next(n for n in tree(p) if n["Node Type"] == "Sort")
            return {n["Relation Name"] for n in tree(sort) if "Relation Name" in n}

        join = """ from events e join teams t on e.team = t.id
                   left join people p on p.id = e.person where t.kind = 1 """
        head = "select e.id, p.label" + join + "order by "
        suffix = " limit 31 offset 5"
        stmt = head + """case when t.name = 'a' then 1 else 2 end,
                         case when e.status = 3 then 2 else 1 end, e.id desc""" + suffix
        ids = sorted(range(2, 12001, 2), key=lambda i: (i % 40 + 1 >= 12, i % 7 == 3, -i))
        expected = [(i, str(i % 3001) if i % 3001 else None) for i in ids[5:36]]
        assert db.execute(stmt).fetchall() == expected
        if db.execute("select current_setting('pgrust.point_path', true)").fetchone()[0]:
            for key in ["case when random() < 0.5 then 1 else 2 end",
                        "case when 2 / (e.id - 5) = 1 then 1 else 2 end",
                        "case when p.label = 'a' then 2 else 1 end"]:
                assert "people" in sort_inputs(head + key + ", e.id" + suffix)
            assert "people" not in sort_inputs(stmt), "all lookups are evaluated before limiting"
    finally:
        db.execute("rollback")


if __name__ == "__main__":
    with psycopg.connect(autocommit=True) as conn:
        check(conn)
    print("Conditional order checks passed")
