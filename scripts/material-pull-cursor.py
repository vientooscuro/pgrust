"""Check rescan, demand, payload lifetime and rollback for a materialized join.

Run with psycopg against a test instance using the usual libpq environment.
Each case rolls back its temporary objects. Sequences make extra evaluations visible.
"""

import json

import psycopg


def plan_rows(q, sql):
    doc = q("explain (format json) " + sql, prepare=False).fetchone()[0]
    if isinstance(doc, str):
        doc = json.loads(doc)
    pending = [doc[0]["Plan"]]
    while pending:
        p = pending.pop()
        cs = p.get("Plans", ())
        pending.extend(cs)
        if p["Node Type"] != "Nested Loop" or p.get("Join Type") != "Left":
            continue
        outer = next((c for c in cs if c.get("Parent Relationship") == "Outer"), None)
        inner = next((c for c in cs if c.get("Parent Relationship") == "Inner"), None)
        if (
            outer
            and inner
            and outer["Node Type"] == "CTE Scan"
            and inner["Node Type"] == "Materialize"
        ):
            child = next(c for c in inner["Plans"] if c.get("Parent Relationship") == "Outer")
            assert child["Node Type"] == "Nested Loop", child["Node Type"]
            return outer["Plan Rows"], inner["Plan Rows"]
    raise AssertionError("missing Material over join in the fixture")


def run(case):
    with psycopg.connect(autocommit=True) as db:
        q = db.execute
        q("begin")
        try:
            q("set local statement_timeout='7s'")
            q("set local join_collapse_limit=1")
            q("set local from_collapse_limit=1")
            q("set local enable_hashjoin=off")
            q("set local enable_mergejoin=off")
            q("set local enable_memoize=off")
            q("set local enable_material=on")
            case(q)
        finally:
            q("rollback")


def check_rescan(q):
    q("create temporary sequence material_skew")
    query = """with o(i,k) as materialized ({source}),
                    b(j,k) as materialized (values (1,1),(2,2),(3,2)),
                    w(v) as materialized (values (1),(2),(2),(null::int))
               select o.i,b.j,a.total,r.n,r.stamp
               from o left join (
                 (b cross join lateral (
                     select sum(w.v) total from w where w.v=b.k
                 ) a)
                 cross join lateral (
                     select count(*) n,{stamp} stamp from w where w.v=b.k and a.total>0
                 ) r
               ) on o.k=b.k order by o.i,b.j"""
    skew = """select i,case when mod(i,8)=0 then null::int else 1+mod(i/2,2) end
              from generate_series(1,512) g(i) where mod(i,2)=0"""
    few = "values (1,2),(2,null::int),(3,2),(4,1)"
    for case, source, stamp in (
        ("skew", skew, "b.j::bigint"),
        ("volatile", few, "nextval('material_skew')"),
    ):
        sql = query.format(source=source, stamp=stamp)
        outer, inner = plan_rows(q, sql)
        print(case, "estimates", outer, inner, flush=True)
        assert 0 < outer <= 4 and 0 < inner <= 4, (case, outer, inner)
        inputs = (
            [(i, None if i % 8 == 0 else 1 + (i // 2) % 2) for i in range(2, 513, 2)]
            if case == "skew"
            else [(1, 2), (2, None), (3, 2), (4, 1)]
        )
        if case == "skew":
            assert len(inputs) >= 64 * outer
        for attempt in range(2):
            rows = q(sql, prepare=True).fetchall()
            shift = 3 * attempt if case == "volatile" else 0
            expected = []
            for i, k in inputs:
                if k is None:
                    expected.append((i, None, None, None, None))
                elif k == 1:
                    expected.append((i, 1, 1, 1, shift + 1))
                else:
                    expected.extend([(i, 2, 4, 2, shift + 2), (i, 3, 4, 2, shift + 3)])
            if rows != expected:
                fail = next(
                    (n for n, (x, y) in enumerate(zip(rows, expected)) if x != y),
                    min(len(rows), len(expected)),
                )
                raise AssertionError(
                    (
                        case,
                        attempt,
                        len(rows),
                        len(expected),
                        fail,
                        rows[fail : fail + 1],
                        expected[fail : fail + 1],
                    )
                )
            if case == "volatile":
                assert q("select currval('material_skew')").fetchone() == (shift + 3,)
        print("ok", case, "outer", len(inputs), "rows", len(expected), "ordered twice", flush=True)


def check_growth_and_error(q):
    q("set local plan_cache_mode=force_generic_plan")
    q("create temporary sequence material_grow")
    sql = """with o(i,k) as materialized (values (1,2),(2,1),(3,2),(4,null::int)),
                  b(j,k,p) as materialized (
                    select j,1+mod(j,2),j::text || repeat('x',71)
                    from generate_series(1,130) g(j)
                  ),
                  w(v) as materialized (values (1),(2),(2),(null::int))
             select o.i,b.j,b.p,a.total,r.n,r.stamp
             from o left join (
               (b cross join lateral (
                   select sum(w.v) total from w where w.v=b.k
               ) a)
               cross join lateral (
                   select count(*) n,case when b.j=%s::int then 1/(b.j-65)
                                       else nextval('material_grow') end stamp
                   from w where w.v=b.k and a.total>0
               ) r
             ) on o.k=b.k order by o.i,b.j"""
    plan_rows(q, sql.replace("%s", "0"))
    before = 0
    for fault in (0, 65, 0):
        q("savepoint before_growth")
        try:
            rows = q(sql, (fault,), prepare=True).fetchall()
        except psycopg.Error as exc:
            q("rollback to savepoint before_growth")
            if not fault or exc.sqlstate != "22012":
                raise
            before += fault - 1
            print("ok error", exc.sqlstate, "at row", fault, flush=True)
        else:
            assert fault == 0, "division by zero expected at inner row 65"
            expected = [
                (i, j, str(j) + "x" * 71, 4 if k == 2 else 1, k, before + j)
                for i, k in ((1, 2), (2, 1), (3, 2))
                for j in range(1, 131)
                if 1 + j % 2 == k
            ] + [(4, None, None, None, None, None)]
            if rows != expected:
                fail = next(
                    (n for n, (x, y) in enumerate(zip(rows, expected)) if x != y),
                    min(len(rows), len(expected)),
                )
                raise AssertionError(
                    (
                        len(rows),
                        len(expected),
                        fail,
                        rows[fail : fail + 1],
                        expected[fail : fail + 1],
                    )
                )
            before += 130
            print("ok ordered", len(rows), "rows and text payload", flush=True)
        q("release savepoint before_growth")
        now = q("select currval('material_grow')").fetchone()
        assert now == (before,), (fault, before, now)
        print("ok exact calls", before, flush=True)


def check_fetch(q):
    q("create temporary sequence material_fetch")
    sql = """with o(i,k) as materialized (values (1,1),(2,1),(3,1),(4,1)),
                  b(j,k) as materialized (values (1,1),(2,1),(3,1)),
                  w(v) as materialized (values (1),(2),(2),(null::int))
             select o.i,b.j,a.total,r.n,r.stamp
             from o left join (
               (b cross join lateral (
                   select sum(w.v) total from w where w.v=b.k
               ) a)
               cross join lateral (
                   select count(*) n,nextval('material_fetch') stamp
                   from w where w.v=b.k and a.total>0
               ) r
             ) on o.k=b.k"""
    assert q("select nextval('material_fetch')").fetchone() == (1,)
    for close_early, base in ((True, 1), (False, 2)):
        q("declare partial_join no scroll cursor for " + sql)

        def current():
            return q("select currval('material_fetch')").fetchone()[0]

        assert current() == base
        rows = q("fetch forward 1 from partial_join").fetchall()
        assert len(rows) == 1 and rows[0][2:] == (1, 1, base + 1), rows
        assert current() == base + 1, ("read ahead", current(), base)
        if not close_early:
            rows += q("fetch forward 1 from partial_join").fetchall()
            assert current() == base + 2, ("second fetch", current(), base)
            rows += q("fetch forward all from partial_join").fetchall()
            assert current() == base + 3, ("replayed inner", current(), base)
            assert sorted((i, j, a, n) for i, j, a, n, _ in rows) == [
                (i, j, 1, 1) for i in range(1, 5) for j in range(1, 4)
            ]
            stamps = {j: {s for _, key, _, _, s in rows if key == j} for j in range(1, 4)}
            assert all(len(v) == 1 for v in stamps.values()), stamps
            assert set.union(*stamps.values()) == set(range(base + 1, base + 4)), stamps
        q("close partial_join")
        assert current() == base + (1 if close_early else 3)
        print("ok", "early close" if close_early else "fetch and replay", current(), flush=True)


def check_delayed_fill(q):
    sql = """with o(i,k) as materialized (values (1,null::int),(2,1),(3,2),(4,2)),
                 b(k,j) as materialized (values (1,3),(2,1),(2,2)),
                 w(v) as materialized (
                     select nextval('fill_calls') from (values (1),(2),(3),(4)) src(n)
                 )
             select o.i,b.j,a.total from o left join (
                 (select sum(rn)::bigint as total
                  from (select row_number() over (order by v) rn from w where v<=2) z) a
                 cross join b
             ) on b.k=o.k"""
    ordered = sql + " order by o.i,b.j"
    expected = [(1, None, None), (2, 3, 3), (3, 1, 3), (3, 2, 3), (4, 1, 3), (4, 2, 3)]
    q("create temporary sequence fill_calls")
    assert q(sql + " where o.i < 0 order by o.i,b.j", prepare=False).fetchall() == []
    assert q("select is_called from fill_calls").fetchone() == (False,)
    assert q(ordered, prepare=True).fetchall() == expected
    assert q("select currval('fill_calls')").fetchone() == (4,)
    assert q(ordered, prepare=True).fetchall() == [(i, j, None) for i, j, _ in expected]
    assert q("select currval('fill_calls')").fetchone() == (8,)
    q("declare fill_cursor scroll cursor for " + ordered)
    assert q("fetch forward 3 from fill_cursor").fetchall() == [
        (i, j, None) for i, j, _ in expected[:3]
    ]
    assert q("fetch backward 2 from fill_cursor").fetchall() == [
        (i, j, None) for i, j, _ in expected[1::-1]
    ]
    q("close fill_cursor")
    assert q("select currval('fill_calls')").fetchone() == (12,)
    print("deferred fill on sorted reads ok", flush=True)


if __name__ == "__main__":
    run(check_delayed_fill)
    run(check_rescan)
    run(check_growth_and_error)
    run(check_fetch)
