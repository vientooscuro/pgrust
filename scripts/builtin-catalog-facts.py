"""A local probe for builtin metadata reuse. All state and DDL roll back."""

import psycopg


def check(db):
    db.execute("begin")
    try:
        db.execute("set local statement_timeout='5s'")
        db.execute("set local plan_cache_mode=force_generic_plan")
        # Recompute every held hit under PGRust's own checker. On pg this
        # dotted name is a transaction-local placeholder GUC.
        db.execute("set local pgrust.gravity_front_check='on'")
        db.execute("create temporary table catalog_facts (i int, t text)")
        db.execute("insert into catalog_facts values (1,'xY'),(2,'azÄ'),(3,null),(4,'')")
        sql = """select i,
            upper(t collate "C"), lower(t collate "C"),
            lower(upper(t collate "C")),upper(lower(t collate "C")),
            upper(t),lower(t), length(t),length(lower(t collate "C")),
            abs(i-%s::int),abs(%s::int-i),abs(i*2),abs(i-5),
            abs(i+%s::numeric),abs(i-%s::numeric)
            from catalog_facts order by i"""

        # Default collation follows the cluster. Compare its transforms to
        # independent one-function statements rather than a Python locale.
        def oracle(p):
            u = dict(db.execute("select i,upper(t) from catalog_facts").fetchall())
            l = dict(db.execute("select i,lower(t) from catalog_facts").fetchall())
            for i, t in db.execute("select i,t from catalog_facts order by i").fetchall():
                c = t.encode().upper().decode() if t is not None else None
                d = t.encode().lower().decode() if t is not None else None
                n = len(t) if t is not None else None
                z = abs(i - p) if p is not None else None
                yield (
                    i,
                    c,
                    d,
                    d,
                    c,
                    u[i],
                    l[i],
                    n,
                    n,
                    z,
                    z,
                    abs(i * 2),
                    abs(i - 5),
                    abs(i + p) if p is not None else None,
                    z,
                )

        for k, (p, binary) in enumerate(
            [(2, False), (-1, True), (None, True), (0, False), (-1, False), (None, True)]
        ):
            if k == 3:
                db.execute("alter table catalog_facts add column extra int")
                db.execute("update catalog_facts set t='reBound' where i=1")
            got = db.execute(sql, (p, p, p, p), binary=binary, prepare=True).fetchall()
            assert got == list(oracle(p)), ("metadata, bind or collation", k)
        db.execute("create temporary sequence catalog_facts_seq")
        vol = """select abs(nextval('catalog_facts_seq')::int),abs(nextval('catalog_facts_seq')::int),
                case when i=1 then abs(12/i) else abs(12/(i-i)) end
                from catalog_facts where i=1"""
        for i in range(4):
            assert db.execute(vol, prepare=True).fetchall() == [(2 * i + 1, 2 * i + 2, 12)], "volatile evaluations"
        for j, (expr, code) in enumerate([("abs(i-i-2147483647-1)", "22003"), ("abs(8/(i-i))", "22012")]):
            db.execute("savepoint invalid_input")
            try:
                db.execute("select abs(i), " + expr + " from catalog_facts where i=1").fetchall()
            except psycopg.Error as exc:
                assert exc.sqlstate == code, (j, exc.sqlstate)
                db.execute("rollback to savepoint invalid_input")
                db.execute("release savepoint invalid_input")
            else:
                raise AssertionError(("expected expression error", j))
    finally:
        db.execute("rollback")


try:
    with psycopg.connect(autocommit=True, prepare_threshold=None) as db:
        check(db)
except psycopg.Error as exc:
    raise SystemExit("sqlstate " + str(exc.sqlstate)) from None
print("builtin reads, held checker, collation, nulls, binds, ddl, volatile calls and errors ok")
