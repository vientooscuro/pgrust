"""LEFT LATERAL with one selected inner row, multi-match tails and partial reads."""

import psycopg


def check(db):
    db.execute("begin")
    try:
        db.execute("set local statement_timeout='5s'")
        for cfg in (
            "enable_hashjoin",
            "enable_mergejoin",
            "enable_memoize",
            "enable_indexscan",
            "enable_indexonlyscan",
        ):
            db.execute("set local " + cfg + "=off")
        db.execute("set local plan_cache_mode=force_generic_plan")
        db.execute("create temporary table lateral_outer(id int primary key,k int)")
        db.execute("create temporary table lateral_inner(i int primary key,k int,t text)")
        db.execute("create temporary table lateral_many(id int,seq int,primary key(id,seq))")
        db.execute("insert into lateral_outer values(1,2),(2,1),(3,null),(4,4),(5,2),(6,3)")
        db.execute("""insert into lateral_inner values
          (11,1,'one'),(20,2,null),(24,2,'two'),(26,2,'last'),(30,3,'three'),(80,null,'null-key')""")
        db.execute("insert into lateral_many select i,s from lateral_inner cross join generate_series(1,3)s")
        db.execute("insert into lateral_inner select n,n,null from generate_series(200,400)n")
        db.execute("create index lateral_k on lateral_inner(k)")
        db.execute("analyze lateral_inner")
        db.execute("analyze lateral_many")
        # Five dependent LEFT joins. A downstream expansion can stop inside a matched row.
        sql = """select o.id,x.i,x.t,m.seq,a.i,b.i,c.i,d.i
          from lateral_outer o
          left join lateral (
            select i,t from lateral_inner z where z.k=o.k and i >= %s::int
            order by {order} {bound}
          ) x on {qual}
          left join lateral_many m on m.id=x.i
          left join lateral_inner a on a.i=m.id
          left join lateral_inner b on b.i=a.i
          left join lateral_inner c on c.i=b.i
          left join lateral_inner d on d.i=c.i
          order by o.id,x.i,m.seq"""
        data = {1: [(11, "one")], 2: [(20, None), (24, "two"), (26, "last")], 3: [(30, "three")]}
        keys = (2, 1, None, 4, 2, 3)

        def want(cut, start=0, limit=1, residual=False):
            for o, k in enumerate(keys, 1):
                base = [(i, t) for i, t in data.get(k, []) if cut is not None and i >= cut]
                window = base[start:] if limit is None else base[start : start + limit]
                keep = [(i, t) for i, t in window if not residual or i > 22]
                for i, t in keep:
                    for seq in (1, 2, 3):
                        yield o, i, t, seq, i, i, i, i
                if not keep:
                    yield (o,) + (None,) * 7

        def statement(bound="limit 1", qual="true", order="i"):
            return sql.format(bound=bound, qual=qual, order=order)

        for cutoff, binary in [(0, False), (23, True), (None, False), (25, True), (0, True)]:
            out = db.execute(statement(), (cutoff,), prepare=True, binary=binary).fetchall()
            assert out == list(want(cutoff)), ("ordinary", cutoff)
        for bound, start, n in [("limit 0", 0, 0), ("limit 1 offset 1", 1, 1), ("limit 2", 0, 2)]:
            assert db.execute(statement(bound), (0,)).fetchall() == list(want(0, start, n)), bound
        for n in [1, 0, 2, None, 1]:
            assert db.execute(statement("limit %s::int"), (0, n), prepare=True).fetchall() == list(want(0, 0, n)), n
        assert db.execute(statement(qual="x.i>22"), (0,)).fetchall() == list(want(0, residual=True))
        # Equality to the current outer key makes every matching row a tie.
        for cutoff in (0, 23, 90, None):
            for n in (1, 2, 0):
                tied = statement(f"fetch first {n} rows with ties", order="k")
                rows = db.execute(tied, (cutoff,), prepare=True, binary=n == 2).fetchall()
                assert rows == list(want(cutoff, limit=None if n else 0)), (cutoff, n)
        # A second, varying key breaks the tie.
        separate = statement("fetch first 1 row with ties", order="k,i")
        assert db.execute(separate, (0,)).fetchall() == list(want(0))
        # Missing LEFT matches must null-extend a selected constant too.
        with_const = statement().replace(
            "select i,t from lateral_inner z", "select i,9::int as t from lateral_inner z"
        )
        for cutoff in (0, 23, 90, None):
            got_const = db.execute(with_const, (cutoff,), prepare=True, binary=True).fetchall()
            assert got_const == [r[:2] + (None if r[1] is None else 9,) + r[3:] for r in want(cutoff)], "constant"
        # Re-enter the row after a stop before the nested input's next key.
        db.execute(
            "declare partial_rows no scroll cursor for "
            + statement().replace("%s::int", "0").replace("order by o.id,x.i,m.seq", "")
        )
        got = []
        for size in (1, 2, 1, 3, 1, 16):
            got += db.execute(f"fetch forward {size} from partial_rows").fetchall()
        db.execute("close partial_rows")
        assert sorted(got) == list(want(0)), "cursor"
        db.execute("create temporary sequence lateral_s")
        vol = statement().replace(
            "select i,t from lateral_inner z", "select i,nextval('lateral_s')::text as t from lateral_inner z"
        )
        out = db.execute(vol, (0,)).fetchall()
        assert len(out) == len(list(want(0)))
        assert db.execute("select last_value from lateral_s").fetchone() == (4,)
        # A failing selected projection remains observable, but the unselected second row must not execute.
        expr = statement().replace("o.id,x.i,x.t,m.seq", "o.id,x.i,(1/(x.i-24))::text,m.seq")
        assert len(db.execute(expr, (0,)).fetchall()) == len(list(want(0)))
        db.execute("savepoint lateral_err")
        try:
            db.execute(expr, (23,)).fetchall()
        except psycopg.Error as exc:
            assert exc.sqlstate == "22012", exc.sqlstate
            db.execute("rollback to savepoint lateral_err")
        else:
            raise AssertionError("missing 22012")
        db.execute("set local enable_seqscan=off")
        bitmap = (
            statement()
            .replace("select i,t from lateral_inner z", "select k as i,null::text as t from lateral_inner z")
            .replace("and i >= %s::int", "and z.i >= %s::int")
            .replace("order by i limit 1", "limit 1")
        )
        for x in [0, 25, None, 0]:
            expected = [
                (o, k if any(x is not None and i >= x for i, t in data.get(k, [])) else None) + (None,) * 6
                for o, k in enumerate(keys, 1)
            ]
            assert db.execute(bitmap, (x,), prepare=True).fetchall() == expected, ("bitmap", x)
    finally:
        db.execute("rollback")


try:
    with psycopg.connect(autocommit=True, prepare_threshold=None) as db:
        check(db)
except psycopg.Error as exc:
    raise SystemExit("sqlstate " + str(exc.sqlstate)) from None
print(
    "lateral limit cursor, correlated ties, residuals, dynamic bounds, selected errors and shifted parameters ok"
)
