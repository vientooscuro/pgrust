"""CASE dispatch, nullable branch results and short-circuit order. Temporary objects only."""

import psycopg


def check(db):
    db.execute("begin")
    try:
        db.execute("set local statement_timeout='5s'")
        db.execute("set local plan_cache_mode=force_generic_plan")
        db.execute("create temporary table branch_results(i int, x int, t text)")
        db.execute("""insert into branch_results values
            (1,null,'missing'),(2,0,null),(3,1,'abc'),(4,-1,'def'),(5,2,'ghi'),(6,3,'jkl')""")
        db.execute("insert into branch_results values (7,4,repeat('a',7000))")
        data = [
            (1, None, "missing"),
            (2, 0, None),
            (3, 1, "abc"),
            (4, -1, "def"),
            (5, 2, "ghi"),
            (6, 3, "jkl"),
            (7, 4, "a" * 7000),
        ]
        sql = """select i,
            case when x=%s::int then lower(t)||'!'
                 when x>0 then upper(t)||'@'
                 when x<0 then case when i>3 then upper(t) else (1/(i-i))::text end
                 when x is null then null::text
                 else coalesce(lower(t),'_')||'?' end,
            case x when 1 then i*2 when 2 then i*3 when null then i*0 else i*4 end,
            case when x=0 then i+1 when x is null then null else (12/x)::int end
            from branch_results order by i"""

        def expected(p):
            for i, x, t in data:
                if x is None:
                    s = None
                elif x == p:
                    s = None if t is None else t.lower() + "!"
                elif x > 0:
                    s = t.upper() + "@"
                elif x < 0:
                    s = t.upper()
                else:
                    s = "_?"
                yield (
                    i,
                    s,
                    i * (2 if x == 1 else 3 if x == 2 else 4),
                    None if x is None else i + 1 if x == 0 else 12 // x,
                )

        for p, binary in [(0, False), (1, True), (-1, False), (None, True), (4, False), (0, True)]:
            got = db.execute(sql, (p,), prepare=True, binary=binary).fetchall()
            assert got == list(expected(p)), "branch selection or nullability"
        db.execute("declare branch_cursor no scroll cursor for " + sql.replace("%s::int", "1"))
        got = []
        for k in (1, 2, 1, 2, 2):
            got += db.execute("fetch forward " + str(k) + " from branch_cursor").fetchall()
        db.execute("close branch_cursor")
        assert got == list(expected(1)), "cursor"
        db.execute("create temporary sequence branch_results_s")
        # Neither of the other arms may advance the sequence.
        vol = """select case when x>0 then nextval('branch_results_s')+10
                     when nextval('branch_results_s')>0 then nextval('branch_results_s')+20
                     else nextval('branch_results_s')+30 end from branch_results where i=%s"""
        for i, answer in [(3, 11), (2, 23), (7, 14), (1, 26)]:
            assert db.execute(vol, (i,), prepare=True).fetchall() == [(answer,)], "volatile branch"
        assert db.execute("select last_value from branch_results_s").fetchone() == (6,)
        # A selected test, WHEN or result raises before another effect can run.
        for j, expr in enumerate(
            [
                "case 1/x when 1 then nextval('branch_results_s') else nextval('branch_results_s')+1 end",
                "case when 1/x=0 then nextval('branch_results_s') else nextval('branch_results_s')+1 end",
                "case when x=0 then 1/x else nextval('branch_results_s')+1 end",
                "case when x=1 then nextval('branch_results_s') else 1/x end",
            ]
        ):
            db.execute("savepoint bad_branch")
            try:
                db.execute("select " + expr + " from branch_results where i=2").fetchall()
            except psycopg.Error as exc:
                assert exc.sqlstate == "22012", (j, exc.sqlstate)
                db.execute("rollback to savepoint bad_branch")
                db.execute("release savepoint bad_branch")
            else:
                raise AssertionError(("missing 22012", j))
            assert db.execute("select last_value from branch_results_s").fetchone() == (6,), "effect past error"
    finally:
        db.execute("rollback")


try:
    with psycopg.connect(autocommit=True, prepare_threshold=None) as db:
        check(db)
except psycopg.Error as exc:
    raise SystemExit("sqlstate " + str(exc.sqlstate)) from None
print("nested and simple case, nulls, text, changing parameters, partial cursor, effects and first error ok")
