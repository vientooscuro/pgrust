"""Check a merge estimate without changing the ordering or limiting the scan."""

import psycopg


def walk(node):
    yield node
    for child in node.get("Plans", ()):
        yield from walk(child)


def check(db):
    db.execute("begin")
    try:
        db.execute("set local statement_timeout='5s'")
        db.execute("set local plan_cache_mode=force_generic_plan")
        db.execute("create temporary table form_hit(i int primary key,k int,v text)")
        db.execute("create temporary table form_wide(k int primary key,x int,v text)")
        db.execute("""insert into form_wide
                    select (i-1)*1024+1, i, repeat('wide',20)
                    from generate_series(1,8192)i order by (i*137)%8192""")
        db.execute("""insert into form_hit
                    select i, case when i%11=0 then null else i end, repeat('hit',50)
                    from generate_series(1,1024)i""")
        db.execute("analyze form_hit")
        db.execute("analyze form_wide")

        def query(width):
            computed = ", ".join(
                f"case when m.x is null then t.i+{i} when t.k = m.k then m.x+{i} else 0 end" for i in range(width)
            )
            return f"""select t.i, t.v, m.x, m.v, {computed}
                        from form_hit t left join form_wide m on t.k=m.k
                        where t.i=%s::int limit 50"""

        def run(sql, i, result, width):
            rows = db.execute(sql, (i,), prepare=True, binary=i % 2 == 0).fetchall()
            expect = (
                []
                if not i
                else [
                    (
                        i,
                        "hit" * 50,
                        result,
                        "wide" * 20 if result is not None else None,
                        *((i if result is None else result) + j for j in range(width)),
                    )
                ]
            )
            assert rows == expect, (i, width, len(rows))

        def merge_shape(sql):
            plan = db.execute("explain (format json) " + sql, (1,)).fetchone()[0][0]["Plan"]
            return sum(n["Node Type"] == "Merge Join" and n.get("Join Type") == "Right" for n in walk(plan))

        # Let the normal planner pick the orientation. With disabled costs the
        # guarded price is deliberately unavailable.
        q = query(48)
        natural = merge_shape(q)
        for i, hit in ((1, 1), (2, None), (11, None), (0, None)):
            run(q, i, hit, 48)
        db.execute("update form_hit set k=(8192-1)*1024+1 where i=2")
        db.execute("update form_hit set k=9000001 where i=3")
        # A new IR program sees a late key on its first execution. The older
        # plan sees the same skew after promotion, without re-analyzing.
        late = query(49)
        skewed = merge_shape(late)
        for sql, n in ((late, 49), (q, 48)):
            for i, hit in ((2, 8192), (3, None), (1, 1), (11, None), (0, None)):
                run(sql, i, hit, n)
        # A deferrable constraint cannot prove a single result.
        db.execute("create temporary table form_dups(k int unique deferrable initially deferred,x int,v text)")
        db.execute("insert into form_dups values (1,1,null),(1,2,null),(null,3,null)")
        duplicate = "select t.i,m.x from form_hit t left join form_dups m on t.k=m.k where t.i=%s::int limit 50"
        assert sorted(db.execute(duplicate, (1,), prepare=True).fetchall()) == [(1, 1), (1, 2)]
        assert db.execute(duplicate, (11,), prepare=True).fetchall() == [(11, None)]
        print("natural_right", natural, "skewed_right", skewed, "late gap null rebind duplicate ok")
    finally:
        db.execute("rollback")


with psycopg.connect(autocommit=True, prepare_threshold=None) as con:
    check(con)
