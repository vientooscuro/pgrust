"""Temporary scalar work with a second, independently expensive scan."""

import psycopg


def flatten(n):
    yield n
    for child in n.get("Plans", ()):
        yield from flatten(child)


def trial(db):
    db.execute("begin")
    try:
        db.execute("set local statement_timeout='5s'")
        db.execute("set local plan_cache_mode=force_generic_plan")
        db.execute("create temporary table form_mix_driver(i int primary key, j int)")
        db.execute("insert into form_mix_driver select i, nullif(i%7,0) from generate_series(1,4096)i")
        db.execute("create temporary table form_mix_first(k int)")
        db.execute("insert into form_mix_first values (2),(5),(7)")
        db.execute("create temporary table form_mix_scan(i int, v int)")
        db.execute("insert into form_mix_scan select i, i from generate_series(1,8192)i")
        for tab in ("form_mix_driver", "form_mix_first", "form_mix_scan"):
            db.execute("analyze " + tab)
        width = 300
        fields = ", ".join(
            f"case when p.j is null then -p.i-{k} when p.i < {k} then 2*p.i+{k} else p.j+{k} end" for k in range(width)
        )
        q = f"""select p.i, (select sum(k) from form_mix_first),
                 (select sum(case when s.i=%s::int then 1/(s.i-s.i) else s.v end)
                  from form_mix_scan s where s.i>=%s::int), {fields}
              from form_mix_driver p where p.i=%s::int limit 50"""

        def read(i, start, binary, changed=False):
            actual = db.execute(q, (0, start, i), prepare=True, binary=binary).fetchall()
            total = None if not start or start > 8192 else sum(range(start, 8193)) + int(changed)
            want = (
                []
                if not i
                else [
                    (i, 14, total, *(-i - j if i % 7 == 0 else 2 * i + j if i < j else i % 7 + j for j in range(width)))
                ]
            )
            assert actual == want, "mixed statement returned stale values"

        for i, key in enumerate(((1, 8192), (7, 1), (4096, 2), (0, 1), (None, 2), (2, None), (19, 8193))):
            read(*key, i % 2 == 1)
        db.execute("savepoint form_guard")
        try:
            db.execute(q, (8192, 8192, 1), prepare=True).fetchall()
        except psycopg.Error as e:
            assert e.sqlstate == "22012", e.sqlstate
        else:
            raise AssertionError("selected scan error missing")
        finally:
            db.execute("rollback to savepoint form_guard")
            db.execute("release savepoint form_guard")
        db.execute("update form_mix_scan set v=v+1 where i=8192")
        read(7, 8192, False, True)
        read(1, 1, True, True)
        plan = db.execute("explain (format json) " + q, (0, 8192, 1), prepare=False).fetchone()[0][0]["Plan"]
        roots = list(flatten(plan))
        init = sum(n.get("Parent Relationship") == "InitPlan" for n in roots)
        scans = sum(n.get("Node Type") == "Seq Scan" for n in roots)
        assert init >= 2 and scans >= 2, (init, scans)
        print("init", init, "seq", scans, "text, binary, rebind, error, recovery and later changes passed")
    finally:
        db.execute("rollback")


try:
    with psycopg.connect(autocommit=True, prepare_threshold=None) as db:
        trial(db)
except psycopg.Error as e:
    raise SystemExit("sqlstate " + str(e.sqlstate)) from None
