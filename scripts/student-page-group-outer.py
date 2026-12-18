"""Sort a selective, preserved scan before joining its fanout."""
import psycopg


def walk(node):
    yield node
    for sub in node.get("Plans", []):
        yield from walk(sub)


def check(db):
    db.execute("begin")
    for opt in ("enable_hashjoin=off", "enable_mergejoin=off", "enable_hashagg=off",
                "enable_material=off", "max_parallel_workers_per_gather=0"):
        db.execute("set local " + opt)
    db.execute("create temp table item(id int primary key, name text, note text)")
    load = """
        insert into item
        select i, case when i%40=0 then 'main' when i%7<>0 then 'other'||i::text end,
            repeat('a',180) from generate_series(1,12000) t(i)
    """
    db.execute(load)
    db.execute("insert into item values(12001,'mask',null),(12002,'ma',null)")
    db.execute("create temp table link(item int, contact int)")
    db.execute("create index on link(item)")
    db.execute("insert into link select i%2000+1, i%200 from generate_series(1,60000) t(i)")
    db.execute("insert into link values (2000,null), (2000,999), (3000,1), (3000,1)")
    db.execute("create temp table contact(id int primary key)")
    db.execute("insert into contact select i from generate_series(0,199) t(i)")
    for rel in ("item", "link", "contact"):
        db.execute("analyze " + rel)
    sql = """select i.id, i.name, count(c.id) from item i
        left join link l on l.item=i.id
        left join contact c on c.id=l.contact
        where i.name like 'ma%' and i.name not like 'mask' group by i.id, i.name"""

    def plan(q):
        p = db.execute("explain (format json) " + q).fetchone()[0][0]["Plan"]
        return p

    def early(node):
        return any(n["Node Type"] == "Sort" and n["Plans"][0].get("Relation Name") == "item"
                   for n in walk(node))

    expected = [(i, "main", 30 if i<=2000 else 2 if i==3000 else 0) for i in range(40,12001,40)]
    expected.append((12002, "ma", 0))
    page = "select * from (" + sql + ") q limit 250"
    assert early(plan(sql))
    assert db.execute(sql).fetchall() == expected
    assert early(plan(page))
    assert db.execute(page).fetchall() == expected[:250]

    # Preserve the earlier choice for untrusted input, effects, ordered
    # transitions, and groupings whose keys admit duplicate rows.
    db.execute("create temp sequence calls")
    for query in (
        sql.replace("count(c.id)", "count(c.id order by l.contact)"),
        sql.replace("count(c.id)", "count(distinct c.id)"),
        sql.replace("i.id, i.name", "i.name"),
        sql.replace("where i.name", "where nextval('calls')>0 and i.name"),
        sql.replace("where i.name", "where 1/(i.id-40)=0 and i.name"),
    ):
        assert not early(plan(query))
    db.execute("set local enable_sort=off")
    assert not early(plan(sql))
    db.execute("set local enable_sort=on")

    # The prefiltered btree delivers 1+2+4+8+16 keys in five windows.
    # Group 31 needs the first row of group 32, hence another 32 keys.
    db.execute("truncate item")
    db.execute(load.replace("i%40", "i%130"))
    db.execute("insert into item values(12001,'mask',null),(12002,'ma',null)")
    db.execute("analyze item")
    expected = [(i, "main", 30 if i <= 2000 else 0) for i in range(130, 12001, 130)]
    for bound in (1, 30, 31, 50, 62, 63):
        page = "select * from (" + sql + f") q limit {bound}"
        assert early(plan(page)) == (bound >= 31)
        assert db.execute(page).fetchall() == expected[:bound]
    db.execute("rollback")


if __name__ == "__main__":
    with psycopg.connect(autocommit=True) as db:
        check(db)
