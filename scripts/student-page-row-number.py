"""Number complete sort runs across spills, cursor fetches, rescans and nested readers."""
import psycopg


def check_numeric(db):
    db.execute("begin")
    try:
        db.execute("set local work_mem = '64kB'")
        db.execute("set local max_parallel_workers_per_gather = 0")
        db.execute("create temporary table prices(i int, price numeric, label text)")
        db.execute("""
            insert into prices
            select i, case i%8 when 0 then null when 1 then '-Infinity'::numeric
                            when 2 then -1.25 when 3 then -1.250 when 4 then 2.5
                            when 5 then 'Infinity'::numeric when 6 then 'NaN'::numeric else 2.50 end,
                   repeat(i::text, 40)
            from generate_series(1,1600) g(i)
        """)
        db.execute("analyze prices")
        query = """select i,price,label,row_number() over(order by price desc nulls last,i)
                   from prices order by price desc nulls last,i"""
        plan = db.execute("explain (analyze, timing off, summary off, buffers, format json) " + query).fetchone()[0][0]["Plan"]
        assert plan["Node Type"] == "WindowAgg" and plan["Plans"][0]["Node Type"] == "Sort"
        assert plan["Temp Written Blocks"] > 0
        ranks = [5, 4, 3, 3, 2, 1, 0, 2]
        values = ["None", "-Infinity", "-1.25", "-1.250", "2.5", "Infinity", "NaN", "2.50"]
        ids = sorted(range(1,1601), key=lambda i: (ranks[i%8], i))
        expected = [(i, values[i%8], str(i)*40, n) for n, i in enumerate(ids, 1)]
        got = [(i, str(v), s, n) for i, v, s, n in db.execute(query)]
        assert got == expected
        got = db.execute("""
            with ranked as materialized (
                select i, row_number() over(order by price desc nulls last,i) as n,
                       case when i=6 then (select count(*) from prices) else i*2 end as v
                from prices
            )
            select i,n,v from ranked order by n limit 9
        """).fetchall()
        assert got == [(i, n, 1600 if i == 6 else i*2) for n, i in enumerate(ids[:9], 1)]
    finally:
        db.execute("rollback")


def check(db):
    db.execute("begin")
    db.execute("set local work_mem = '64kB'")
    db.execute("set local max_parallel_workers_per_gather = 0")
    db.execute("create temporary table numbered(i integer, k integer, payload text)")
    db.execute("""
        insert into numbered
        select i, case when i % 7 <> 0 then i % 11 end,
               case when i = 503 then repeat('x', 70000) else repeat(i::text, 80) end
        from generate_series(1, 1600) g(i)
    """)
    db.execute("analyze numbered")
    order = "k desc nulls last, i"
    query = f"select i,k,payload,row_number() over(order by {order}) from numbered"
    ordered = query + " order by " + order
    source = [(i, i % 11 if i % 7 else None, "x" * 70000 if i == 503 else str(i) * 80)
              for i in range(1, 1601)]
    source.sort(key=lambda r: (r[1] is None, -(r[1] or 0), r[0]))
    ref = [(*r, pos) for pos, r in enumerate(source, 1)]
    plan = db.execute("explain (analyze, timing off, summary off, buffers, format json) " + ordered).fetchone()[0][0]["Plan"]
    assert plan["Node Type"] == "WindowAgg" and plan["Plans"][0]["Node Type"] == "Sort"
    assert plan["Temp Written Blocks"] > 0
    assert db.execute(ordered).fetchall() == ref
    assert db.execute(ordered + " limit 17 offset 425").fetchall() == ref[425:442]
    assert db.execute(ordered + " limit 0").fetchall() == []
    assert db.execute(query + " where i < 0").fetchall() == []

    # Peers may permute. The row numbers must follow the actual output order.
    ties = db.execute("select i,k,row_number() over(order by k desc nulls last) from numbered").fetchall()
    assert sorted(i for i, _, _ in ties) == list(range(1, 1601))
    assert [(k, n) for _, k, n in ties] == [(k, n) for _, k, _, n in ref]

    db.execute("declare numbered_cursor no scroll cursor for " + ordered)
    assert db.execute("fetch forward 17 from numbered_cursor").fetchall() == ref[:17]
    assert db.execute("fetch forward 711 from numbered_cursor").fetchall() == ref[17:728]
    assert db.execute("fetch forward all from numbered_cursor").fetchall() == ref[728:]
    db.execute("close numbered_cursor")

    db.execute("declare numbered_scroll scroll cursor for " + ordered)
    assert db.execute("fetch forward 492 from numbered_scroll").fetchall() == ref[:492]
    assert db.execute("fetch backward 3 from numbered_scroll").fetchall() == ref[488:491][::-1]
    assert db.execute("fetch forward 3 from numbered_scroll").fetchall() == ref[489:492]
    db.execute("close numbered_scroll")

    got = db.execute("""
        select r.ord,u.i,u.n
        from (values (1, 14), (2, 191), (3, 14), (4, 5000)) as r(ord, lo)
        cross join lateral (
            select i,row_number() over(order by k desc nulls last,i) as n
            from numbered where i between r.lo and r.lo + 4
        ) u order by r.ord,u.n
    """).fetchall()
    assert got == [(j, t[0], n) for j, x in enumerate((14, 191, 14, 5000), 1)
                   for n, t in enumerate((r for r in source if x <= r[0] <= x + 4), 1)]
    db.execute("set local plan_cache_mode = force_generic_plan")
    db.execute("prepare repeated(int) as " + query + " where i <= $1 order by " + order)
    for upto in (8, 800, 0, 8):
        wanted = [(*t, n) for n, t in enumerate((r for r in source if r[0] <= upto), 1)]
        assert db.execute(f"execute repeated({upto})").fetchall() == wanted
    db.execute("deallocate repeated")

    got = db.execute("""
        select * from (
            select i,row_number() over(order by i desc) from numbered where i <= 4
            union all
            select i,row_number() over(order by i desc) from numbered where i between 9 and 11
        ) u order by i
    """).fetchall()
    assert got == [(1, 4), (2, 3), (3, 2), (4, 1), (9, 3), (10, 2), (11, 1)]
    got = db.execute("""
        with s as materialized (
            select i,row_number() over(order by k desc nulls last,i) as n from numbered
        )
        select (select sum(n) from s),(select max(n) from s where i < 500)
    """).fetchone()
    assert got == (sum(x[3] for x in ref), max(x[3] for x in ref if x[0] < 500))

    # A partition, a run condition or an additional function retains the window.
    parts = db.execute("""
        select i,k,row_number() over(partition by k order by i)
        from numbered order by k desc nulls last,i
    """).fetchall()
    seen = {}
    for j, (i, k, n) in enumerate(parts):
        seen[k] = seen.get(k, 0) + 1
        assert (i, k, n) == (source[j][0], source[j][1], seen[k])
    assert len(parts) == len(ref)
    got = db.execute("""
        select i,n from (
            select i,row_number() over(order by k desc nulls last,i) as n from numbered
        ) s where n <= 6 order by n
    """).fetchall()
    assert got == [(r[0], r[3]) for r in ref[:6]]
    got = db.execute("""
        select i,row_number() over w,lag(i) over w
        from numbered window w as (order by k desc nulls last,i)
        order by k desc nulls last,i
    """).fetchall()
    assert got == [(t[0], j + 1, source[j - 1][0] if j else None) for j, t in enumerate(source)]

    # An unneeded InitPlan or a later output row must not raise early.
    db.execute("""
        prepare active(int,int,int) as
        select i,row_number() over (order by i),
               case when i=$1 then (select 10/$2 from numbered where i=1) else i end as v
        from numbered order by i limit $3
    """)
    for params, wanted in [("3,0,2", [1, 2]), ("0,0,4", [1, 2, 3, 4]), ("3,2,4", [1, 2, 5, 4])]:
        assert db.execute("execute active(" + params + ")").fetchall() == [
            (i, i, v) for i, v in enumerate(wanted, 1)]
    db.execute("prepare expr(int,int) as select i,row_number() over(order by i),10/(i-$1) from numbered order by i limit $2")
    assert db.execute("execute expr(3,2)").fetchall() == [(1, 1, -5), (2, 2, -10)]
    for call in ("active(3,0,3)", "expr(3,3)"):
        db.execute("savepoint before_error")
        try:
            db.execute("execute " + call)
        except psycopg.errors.DivisionByZero:
            db.execute("rollback to savepoint before_error")
        else:
            raise AssertionError("an emitted projection lost a division by zero")
    db.execute("deallocate active")
    db.execute("deallocate expr")
    db.execute("create temporary sequence numbered_calls")
    got = db.execute("""
        select i,row_number() over(order by i),
               case when i % 2 = 1 then nextval('numbered_calls') end
        from numbered order by i limit 4
    """).fetchall()
    assert got == [(1, 1, 1), (2, 2, None), (3, 3, 2), (4, 4, None)]
    assert db.execute("select last_value from numbered_calls").fetchone() == (2,)
    db.execute("rollback")


if __name__ == "__main__":
    with psycopg.connect(autocommit=True) as conn:
        check(conn)
        check_numeric(conn)
