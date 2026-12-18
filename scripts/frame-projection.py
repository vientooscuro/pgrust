"""Forwarded columns and frame-local text comparisons under nested scans."""

from decimal import Decimal

import psycopg


def check_columns(db):
    db.execute("begin")
    try:
        db.execute("set local statement_timeout='5s'")
        db.execute("set local plan_cache_mode='force_generic_plan'")
        db.execute("create temporary table forward_keys(i int primary key,a text,gone text,b text,v numeric(7,2))")
        db.execute(
            """insert into forward_keys values(1,'Ч',null,'x',1.11),(2,null,null,'y',2),(3,'a',null,null,null)"""
        )
        db.execute("alter table forward_keys drop column gone")
        db.execute("alter table forward_keys add column more text default 'before'")
        db.execute("insert into forward_keys values(4,'last','z',-1.23,null)")
        data = [
            (1, "Ч", "x", Decimal("1.11"), "before"),
            (2, None, "y", Decimal("2.00"), "before"),
            (3, "a", None, None, "before"),
            (4, "last", "z", Decimal("-1.23"), None),
        ]
        for predicate in ("false", "null::boolean", "i=1 and i=2"):
            assert db.execute(f"select i,a,b,v,more,i from forward_keys where {predicate}").fetchall() == []
            r = db.execute(f"""select x.i,y.v,y.b,x.a,x.more,x.i from forward_keys x
                left join (select i,v,b from forward_keys where {predicate}) y on y.i=x.i
                order by x.i""").fetchall()
            assert r == [(i, None, None, a, m, i) for i, a, b, v, m in data], predicate
        q = """with c as materialized (
                 select b,more,i,v,a,i as k from forward_keys where i>%s::int
             )
             select u.i,u.a,u.b,u.i,u.b,u.m,u.v,u.a,u.v from (
                 select i,a,b,more as m,v from c where k<=2
                 union all select k,b,a,more,v from c where k>2
             )u order by u.i limit 4"""
        for n, binary in ((0, False), (1, True), (4, True), (None, False), (2, True)):
            got = db.execute(q, (n,), prepare=True, binary=binary).fetchall()
            expected = []
            for i, a, b, v, m in data:
                if n is None or i <= n:
                    continue
                if i > 2:
                    a, b = b, a
                expected.append((i, a, b, i, b, m, v, a, v))
            assert got == expected, n
            assert all(r[6] is None or r[6].as_tuple().exponent == -2 for r in got)
        # A whole row in the same projection must retain the composite layout.
        q2 = """select e.i,(e).more,(e).b,e.a,e.i,e.b,e.i,e.more,e is null,
                    (select count(*) from forward_keys x where x.i < (e).i)
             from forward_keys e order by e.i"""
        assert db.execute(q2).fetchall() == [(i, m, b, a, i, b, i, m, False, i - 1) for i, a, b, _, m in data]
    finally:
        db.execute("rollback")


def check_text(db):
    db.execute("begin")
    try:
        db.execute("set local statement_timeout='5s'")
        db.execute("set local plan_cache_mode=force_generic_plan")
        db.execute(
            'create temporary table frame_text(i int primary key, t text collate "C", b char(6) collate "C")'
        )
        data = ["", "abc", "abc ", "abc  ", "x", "X", "янв", "май", "Aug", "М", "0", None]
        long = "Яx" * 1600
        db.execute("""insert into frame_text select i,
                 (array['','abc','abc ','abc  ','x','X','янв','май','Aug','М','0',null]::text[])[1+i%12],
                 (array['','abc','abc ','abc  ','x','X','янв','май','Aug','М','0',null]::text[])[1+i%12]
                 from generate_series(1,801)i""")
        db.execute("insert into frame_text values(802,repeat('Яx',1600),null)")
        db.execute("analyze frame_text")
        data = [(i, data[i % 12], data[i % 12]) for i in range(1, 802)] + [(802, long, None)]
        literals = ["abc", "abc  ", "", "X", "x", "янв", "май", "М", "unknown", "abc ", "0"]
        predicates = [(col, lit) for col in ("t", "b") for lit in literals]
        terms = [f"(select sum(n) from g where {col}='{lit}')" for col, lit in predicates]
        terms.extend(
            [
                "(select sum(n) from g where t=%s::text)",
                "(select sum(n) from g where t is null)",
                "(select sum(n) from g where t='abc' or t='янв')",
            ]
        )
        q = (
            """with g as materialized (
                 select t,b,count(*) n from frame_text where i<=%s::integer group by t,b
              ) select """
            + ",".join(terms)
            + " limit 1"
        )

        def expected(n, bind):
            vals = [(t, b) for i, t, b in data if i <= (n or 0)]

            def count(p):
                return sum(int(p(t, b)) for t, b in vals) or None

            out = []
            for col, value in predicates:
                out.append(
                    count(
                        lambda t, b: (
                            t == value if col == "t" else b is not None and b.rstrip(" ") == value.rstrip(" ")
                        )
                    )
                )
            return tuple(
                out
                + [
                    count(lambda t, b: t is not None and t == bind),
                    count(lambda t, b: t is None),
                    count(lambda t, b: t in ("abc", "янв")),
                ]
            )

        for n, bind, binary in (
            (802, long, True),
            (104, None, False),
            (0, "x", False),
            (13, "abc ", True),
            (None, "М", True),
            (802, "", False),
        ):
            row = db.execute(q, (n, bind), binary=binary, prepare=True).fetchone()
            assert row == expected(n, bind), (n, binary)
        # Keep the plan shape, replace the literal payloads.
        q2 = q.replace("where t='X')", "where t='Y')")
        changed = db.execute(q2, (802, "x")).fetchone()
        want = list(expected(802, "x"))
        want[literals.index("X")] = None
        assert changed == tuple(want)
        nested = """select e.i,e.t='abc',e.b='abc ',e.t='янв',
                          (select count(*) from frame_text d
                           where d.i<=e.i and (d.t='X' or d.t='x' or d.b='abc'))
                     from frame_text e where e.i<=%s::int order by e.i limit 35"""
        with db.cursor(name="frame_reopen") as cursor:
            cursor.execute(nested, (37,))
            got = cursor.fetchmany(2) + cursor.fetchmany(6) + cursor.fetchall()
        rows = []
        for i, t, b in data[:35]:
            cnt = sum(
                1 for j, v, c in data if j <= i and (v in ("X", "x") or c is not None and c.rstrip(" ") == "abc")
            )
            rows.append(
                (
                    i,
                    None if t is None else t == "abc",
                    None if b is None else b.rstrip(" ") == "abc",
                    None if t is None else t == "янв",
                    cnt,
                )
            )
        assert got == rows
    finally:
        db.execute("rollback")


if __name__ == "__main__":
    with psycopg.connect(autocommit=True, prepare_threshold=None) as db:
        check_columns(db)
        check_text(db)
