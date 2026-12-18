"""Check when a page's membership filter can precede its optional lookups."""
import psycopg


def sources(plan):
    if "Relation Name" in plan:
        yield plan["Relation Name"]
    for p in plan.get("Plans", ()):
        yield from sources(p)


def subtrees(plan):
    yield set(sources(plan))
    for p in plan.get("Plans", ()):
        yield from subtrees(p)


def check(db):
    db.execute("begin")
    db.execute("set local join_collapse_limit = 3")
    db.execute("create temporary table messages(id int primary key, contact int, owner int, stage int)")
    db.execute("create temporary table owners(id int primary key, contact int)")
    db.execute("create temporary table stages(id int primary key, priority int)")
    db.execute("create temporary table contacts(id int)")
    db.execute("insert into contacts values (7), (7), (99)")
    db.execute("insert into owners values (2,7), (3,99)")
    db.execute("insert into stages values (1,5), (2,1)")
    db.execute("insert into messages select i, i % 100, i % 4, i % 3 from generate_series(1,10000) g(i)")
    db.execute("create index on messages(contact)")
    for t in ("contacts", "owners", "stages", "messages"):
        db.execute("analyze " + t)
    base = """
        select m.id, o.contact, s.priority from messages m
        left join owners o on m.owner = o.id
        left join stages s on s.id = m.stage
        where """
    tail = """ in (select 7 union select id from contacts)
        order by s.priority nulls last, m.id desc limit 7 offset 2"""
    page = base + "m.contact" + tail
    plan = db.execute("explain (format json) " + page).fetchone()[0][0]["Plan"]
    assert {"messages", "contacts"} in subtrees(plan), list(subtrees(plan))
    for key in ("m.contact", "o.contact"):
        # Filtering on the nullable owner must still consult that lookup.
        expected = []
        for i in range(1, 10001):
            owner = {2: 7, 3: 99}.get(i % 4)
            priority = {1: 5, 2: 1}.get(i % 3)
            if (i % 100 if key == "m.contact" else owner) in (7, 99):
                expected.append((i, owner, priority))
        expected.sort(key=lambda row: (row[2] or 10, -row[0]))
        assert db.execute(base + key + tail).fetchall() == expected[2:9]
    db.execute("rollback")


if __name__ == "__main__":
    with psycopg.connect(autocommit=True) as conn:
        check(conn)
