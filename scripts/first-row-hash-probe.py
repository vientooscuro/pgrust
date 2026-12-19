"""Catalog-priced scalar queries must keep the result and the original execution order."""

import psycopg


def walk(n):
    yield n
    for c in n.get("Plans", ()):
        yield from walk(c)


def check(db):
    db.execute("begin")
    try:
        db.execute("set local statement_timeout='5s'")
        db.execute("set local plan_cache_mode=force_generic_plan")
        db.execute("set local enable_hashjoin=off")
        db.execute("set local enable_mergejoin=off")
        db.execute("create temporary table form_head(i int primary key,k int)")
        db.execute("insert into form_head select i,nullif(i%6,0) from generate_series(1,2048)i")
        db.execute("create temporary table form_cost(v int)")
        db.execute("insert into form_cost select i from generate_series(1,411)i")
        db.execute("create temporary table form_dim(k int primary key,x int)")
        db.execute("insert into form_dim values (1,12),(2,7),(3,null),(4,4)")
        db.execute("create temporary table form_more(k int primary key,y int)")
        db.execute("insert into form_more values (4,400),(7,700)")
        db.execute("create temporary table form_duplicates(k int,x int)")
        db.execute("insert into form_duplicates values (1,21),(1,18),(3,null),(null,77)")
        for tab in ("head", "cost", "dim", "more", "duplicates"):
            db.execute("analyze form_" + tab)
        sql = """select h.i,h.k,d.x,s.y,(select sum(v) from form_cost),case when d.x is null then -1 else d.x+h.i end
               from form_head h left join form_dim d on d.k=h.k left join form_more s on s.k=d.x
               where h.i=%s::int limit 50"""
        d = {1: 12, 2: 7, 3: None, 4: 4}

        def verify(i, binary):
            rows = db.execute(sql, (i,), prepare=True, binary=binary).fetchall()
            want = []
            if i:
                k = i % 6 or None
                x = d.get(k)
                want = [(i, k, x, {4: 400, 7: 700}.get(x), 84666, -1 if x is None else x + i)]
            assert rows == want

        for j, i in enumerate((1, 2, 3, 4, 5, 6, 0, None, 2048, 2)):
            verify(i, bool(j % 2))
        plan = db.execute("explain (format json) " + sql, (2,), prepare=False).fetchone()[0][0]["Plan"]
        builds = sum(
            n["Node Type"] == "Nested Loop"
            and any(
                c.get("Parent Relationship") == "Inner" and c["Node Type"] == "Seq Scan" for c in n.get("Plans", ())
            )
            for n in walk(plan)
        )
        db.execute("update form_dim set x=4 where k=2")
        d[2] = 4
        verify(2, True)
        verify(0, False)
        dup = sql.replace("form_dim d", "form_duplicates d").replace("limit 50", "order by d.x nulls last limit 50")
        assert db.execute(dup, (1,), prepare=True).fetchall() == [
            (1, 1, 18, None, 84666, 19),
            (1, 1, 21, None, 84666, 22),
        ]
        assert db.execute(dup, (6,), prepare=True).fetchall() == [(6, None, None, None, 84666, -1)]
        db.execute("delete from form_dim")
        d.clear()
        verify(2, True)
        print("catalog joins", builds, "bind, null, missing, changing, duplicate and empty dimensions passed")
    finally:
        db.execute("rollback")


with psycopg.connect(autocommit=True, prepare_threshold=None) as db:
    check(db)
