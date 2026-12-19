"""A scalar page with separate producers. Only temporary data in a rolled-back session."""

import psycopg


def walk(t):
    yield t
    for x in t.get("Plans", ()):
        yield from walk(x)


def expect_error(db, sql, params, code):
    db.execute("savepoint demanded_error")
    try:
        db.execute(sql, params, prepare=False).fetchall()
    except psycopg.Error as exc:
        assert exc.sqlstate == code, (code, exc.sqlstate)
    else:
        raise AssertionError(("missing", code))
    finally:
        db.execute("rollback to savepoint demanded_error")
        db.execute("release savepoint demanded_error")


def check(db):
    db.execute("begin")
    try:
        db.execute("set local statement_timeout='5s'")
        db.execute("set local plan_cache_mode=force_generic_plan")
        db.execute("create temporary table form_main(i int primary key, j int)")
        db.execute("insert into form_main select i, nullif(i%7,0) from generate_series(1,4096)i")
        db.execute("create temporary table form_cost(i int primary key,g int)")
        db.execute("insert into form_cost select i, i%10 from generate_series(1,600)i")
        db.execute("create temporary table form_keys(i int, k int)")
        db.execute("create index form_keys_ix on form_keys(k)")
        db.execute("insert into form_keys select i,i/2 from generate_series(1,8192)i")
        for relation in ("form_main", "form_cost", "form_keys"):
            db.execute("analyze " + relation)
        # Many scalar outputs. Only the small independent scans read more than one row.
        width = 56
        expr = ", ".join(
            f"case when p.j is null then -p.i-{j} when p.i < {j} then 2*p.i+{j} else p.j+{j} end" for j in range(width)
        )
        q = f"""select p.i,
            (select count(*) from form_cost where g=3),
            (select sum(i) from form_cost where g=4),
            (select count(*) from form_keys x where x.k=p.i),
            {expr}
            from form_main p where p.i=%s::int limit 50"""
        plan = db.execute("explain (format json) " + q, (1,)).fetchone()[0][0]["Plan"]
        inits = sum(n.get("Parent Relationship") == "InitPlan" for n in walk(plan))
        subs = sum(n.get("Parent Relationship") == "SubPlan" for n in walk(plan))

        def expected(i):
            if not i:
                return []
            count = 1 if i == 4096 else 2
            return [
                (
                    i,
                    60,
                    sum(range(4, 601, 10)),
                    count,
                    *(-i - j if i % 7 == 0 else 2 * i + j if i < j else i % 7 + j for j in range(width)),
                )
            ]

        for j, i in enumerate((1, 7, 4096, None, 0, 55, 2, 1, 4096)):
            assert db.execute(q, (i,), prepare=True, binary=j % 2 == 1).fetchall() == expected(i), j
        assert inits >= 1, "expected separate initialization"
        # Do not drop, duplicate, or eagerly trigger conditional errors.
        for inner, code in (
            ("select 1/(i-i) from form_main where i=1", "22012"),
            ("select i from form_cost where i < 3", "21000"),
        ):
            lazy = f"""select case when p.j is null then ({inner}) else p.i end,
                (select count(*) from form_cost where g=3)
                from form_main p where p.i=%s::int limit 50"""
            assert db.execute(lazy, (1,), prepare=False).fetchall() == [(1, 60)]
            expect_error(db, lazy, (7,), code)
        db.execute("create temporary sequence form_effects")
        effects = """select p.i, (select nextval('form_effects')), (select count(*) from form_cost)
                   from form_main p where p.i=%s::int limit 50"""
        for n, i in enumerate((1, 0, 1, 7)):
            rows = db.execute(effects, (i,), prepare=True).fetchall()
            assert rows == ([] if not i else [(i, 1 if not n else n, 600)]), n
        # A late key under a residual-only sequential scan needs a full read.
        db.execute("create temporary table form_all as select i from generate_series(1,20000)i")
        db.execute("analyze form_all")
        broad = f"""select p.i, (select count(*) from form_all where i=%s::int),
                     {expr} from form_main p where p.i=%s::int limit 50"""
        for key, count in [(20000, 1), (20001, 0)]:
            assert db.execute(broad, (key, 1), prepare=True).fetchone()[:2] == (1, count)
        # Preserve delivery of a cancellation in a selected subquery.
        db.execute("set local statement_timeout='40ms'")
        expect_error(
            db,
            """select p.i, (select pg_sleep(0.2) is null)
            from form_main p where p.i=%s::int limit 50""",
            (7,),
            "57014",
        )
        db.execute("set local statement_timeout='5s'")
        assert db.execute(q, (1,), prepare=True).fetchall() == expected(1)
        print("init", inits, "sub", subs, "generic, null, late, volatile, errors, cancel and recovery ok")
    finally:
        db.execute("rollback")


try:
    with psycopg.connect(autocommit=True, prepare_threshold=None) as db:
        check(db)
except psycopg.Error as exc:
    raise SystemExit("sqlstate " + str(exc.sqlstate)) from None
