"""Check lateral index parameters on optional bitmap scan materialization."""
import psycopg


def walk(n):
    yield n
    for c in n.get("Plans", ()):
        yield from walk(c)


def check(db):
    db.execute("begin")
    try:
        db.execute("create temporary table staff(id int primary key)")
        db.execute("create temporary table shifts(id int primary key, category int)")
        db.execute("create temporary table contracts(staff int, start_day int, enabled bool)")
        db.execute("insert into staff values (1),(2),(3),(2000),(2001)")
        db.execute("insert into shifts select i, i/4 from generate_series(1,8000) i")
        db.execute("insert into contracts select i%2000 + 1, i/2000, i%3=0 from generate_series(0,7999) i")
        db.execute("create index on contracts(staff)")
        db.execute("create index on shifts(category)")
        for table in ("staff","shifts","contracts"):
            db.execute("analyze "+table)
        db.execute("set local enable_indexscan = off")
        db.execute("set local enable_hashjoin = off")
        db.execute("set local enable_mergejoin = off")
        q="""select p.id, a.total from staff p
             left join lateral (
                 select count(c.start_day) as total from shifts s
                 left join contracts c on c.staff = p.id and c.enabled
                     and c.start_day <= (select category from shifts where id=8)
                     and c.start_day <= s.id
                 where s.category=1
             ) a on true order by p.id"""

        def spooled(query):
            root = db.execute("explain (format json) " + query).fetchone()[0][0]["Plan"]
            return any(node["Node Type"] == "Materialize"
                       and node["Plans"][0].get("Relation Name") == "contracts" for node in walk(root))

        plain = q.replace("(select category from shifts where id=8)", "2")
        independent = plain.replace("c.staff = p.id", "c.staff = 1")
        assert spooled(independent)
        assert db.execute(independent).fetchall() == [(i, 4) for i in (1, 2, 3, 2000, 2001)]
        for query in (q, plain):
            if db.execute("select current_setting('pgrust.point_path', true)").fetchone()[0]:
                assert not spooled(query), "correlated bitmap scan needs a fresh seek"
            db.execute("explain (analyze, timing off, format json) " + query)
            assert db.execute(query, prepare=True).fetchall() == [(1, 4), (2, 4), (3, 4), (2000, 4), (2001, 0)]
        db.execute("update contracts set enabled=false where staff = 2")
        assert db.execute(q, prepare=True).fetchall() == [(1, 4), (2, 0), (3, 4), (2000, 4), (2001, 0)]
    finally:
        db.execute("rollback")


if __name__ == "__main__":
    with psycopg.connect(autocommit=True) as db:
        check(db)
    print("Correlated and independent bitmap plans passed")
