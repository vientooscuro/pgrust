"""Page a materialized merge with a unique inner, duplicate and missing keys."""
from collections import Counter

import psycopg


def note(i):
    return None if i % 17 == 0 else str(i) * (900 if i % 97 == 0 else 40)


def expected(keys, inner=False):
    for key in keys:
        match = key % 3 != 0
        if key % 13 == 0 or (inner and not match):
            yield key, None, None, None, None
        else:
            for i in (key * 2 - 1, key * 2):
                yield key, i, note(i), key if match else None, str(key) if match else None


def check(db):
    db.execute("begin")
    try:
        for name in ("enable_seqscan", "enable_nestloop", "enable_hashjoin"):
            db.execute("set local " + name + " = off")
        db.execute("set local join_collapse_limit = 1")
        db.execute("create temporary table ids(i int primary key)")
        db.execute("create temporary table items(r int primary key, owner_id int, note text)")
        db.execute("alter table items alter column note set storage external")
        db.execute("create temporary table owners(i int primary key, suffix text)")
        db.execute("insert into ids select i from generate_series(1,8000) i")
        db.execute("""
            insert into items
            select i, (i+1)/2, case when i%17 <> 0 then
                repeat(i::text, case when i%97=0 then 900 else 40 end) end
            from generate_series(1,16000) i where ((i+1)/2)%13 <> 0
            order by (i*947)%16001
        """)
        db.execute("insert into items values (0,null,'orphan')")
        db.execute("insert into owners select i, i::text from generate_series(1,8000) i where i%3<>0")
        db.execute("create index on items(owner_id)")
        for t in ("items", "ids", "owners"):
            db.execute("analyze " + t)
        q = """
            select a.i, b.r, b.note, c.i, c.suffix from ids a
            left join (items b left join owners c on b.owner_id=c.i) on a.i=b.owner_id
            order by a.i
        """
        explain = "explain (analyze,verbose,buffers,timing off,format json) "
        root = db.execute(explain + q + " limit 50").fetchone()[0][0]["Plan"]
        merge = root["Plans"][0]
        assert merge["Node Type"] == "Merge Join"
        material = merge["Plans"][1]
        assert material["Node Type"] == "Materialize"
        lookup = material["Plans"][0]
        assert lookup["Node Type"] == "Merge Join" and lookup["Inner Unique"]
        blocks = sum(root.get(s + " Blocks", 0) for s in ("Local Read", "Local Hit"))
        assert 0 < blocks < 1200, f"first page read {blocks} local blocks"

        history = q.replace("c.suffix from", """c.suffix,
            (select jsonb_agg(u.i) from owners u where u.i=a.i) from""")
        root = db.execute(explain + history + " limit 50").fetchone()[0][0]["Plan"]
        blocks = sum(root.get(s + " Blocks", 0) for s in ("Local Read", "Local Hit"))
        assert 0 < blocks < 1400, f"scalar subquery read {blocks} local blocks"
        page = list(expected(range(1, 100)))
        actual = db.execute(history + " limit %s", (len(page),)).fetchall()
        assert Counter(r[:-1] for r in actual) == Counter(page)
        assert all(r[-1] == ([r[0]] if r[0] % 3 else None) for r in actual)

        db.execute("set local plan_cache_mode = force_generic_plan")
        for inner in (False, True):
            sql = (q.replace("left join owners", "join owners") if inner else q) + " limit %s offset %s"
            first = list(expected(range(1, 67), inner))
            second = list(expected(range(67, 1502), inner))
            for rows, offset in ((first, 0), (second, len(first)), (first, 0)):
                actual = db.execute(sql, (len(rows), offset), prepare=True).fetchall()
                # Stop at complete peer groups. Ties inside a group have no specified order.
                assert [r[0] for r in actual] == [r[0] for r in rows]
                assert Counter(actual) == Counter(rows)
        db.execute("set local work_mem = '64kB'")
        db.execute("set local plan_cache_mode = force_custom_plan")
        rows = list(expected(range(1,2600)))
        actual = db.execute(q + " limit " + str(len(rows))).fetchall()
        assert Counter(actual) == Counter(rows)
        db.execute("set local work_mem = '4MB'")
        # A pull may read beyond its caller's page. Report the exception
        # only when the caller actually asks for the failing group.
        late = q.replace("owners c", "(select i, suffix || (1/(i-100))::text as suffix from owners) c")
        assert len(db.execute(late + " limit 7").fetchall()) == 7
        db.execute("savepoint before_error")
        try:
            db.execute(late + " limit 420")
            raise AssertionError("expected error in the requested page")
        except psycopg.errors.DivisionByZero:
            db.execute("rollback to savepoint before_error")
        db.execute("update owners set suffix=null where i=1")
        assert db.execute(q + " limit 1").fetchone()[-1] is None
    finally:
        db.execute("rollback")


if __name__ == "__main__":
    with psycopg.connect(autocommit=True) as db:
        check(db)
    print("Nested merge pages passed")
