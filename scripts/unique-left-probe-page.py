"""Exercise the unique LEFT probe path without a sort between joins and LIMIT."""

import psycopg


def run(db):
    db.execute("begin")
    try:
        db.execute("set local statement_timeout='5s'")
        db.execute("set local plan_cache_mode=force_generic_plan")
        db.execute("set local enable_mergejoin=off")
        db.execute("set local enable_memoize=off")
        db.execute("set local join_collapse_limit=1")
        db.execute("create temporary table probe_page_a(i int primary key,k int)")
        db.execute("create temporary table probe_page_b(k int primary key,t text)")
        db.execute("create temporary table probe_page_c(k int primary key,z int)")
        db.execute(
            "insert into probe_page_a select i,case when i%9<>0 then i%11 end from generate_series(1,30)i"
        )
        db.execute(
            "insert into probe_page_b select i,case when i%5<>0 then 'ж'||i::text end from generate_series(0,10)i where i<>4"
        )
        db.execute(
            "insert into probe_page_c select i,case when i%3<>0 then 7*i end from generate_series(0,10)i where i<>8"
        )
        for k in "abc":
            db.execute("analyze probe_page_" + k)
        expr = ",".join(
            f"case when c.z is null then b.t||'n{j}' else b.t||':'||c.z::text||':{j}' end" for j in range(8)
        )

        def sql(extra="", right="probe_page_c", post="", limit=44):
            return f"""select a.i,b.k,b.t,c.k,c.z,{expr}{extra}
                from probe_page_a a left join probe_page_b b on b.k=a.k
                left join {right} c on c.k=a.k where a.i>=%s::int {post} limit {limit}"""

        def expected(lo):
            rows = []
            for i in range(lo or 31, 31):
                k = i % 11 if i % 9 else None
                b = None if k == 4 else k
                t = "ж" + str(b) if b is not None and b % 5 else None
                c = None if k == 8 else k
                z = c * 7 if c is not None and c % 3 else None
                words = tuple(
                    None if t is None else t + ("n" if z is None else ":" + str(z) + ":") + str(j)
                    for j in range(8)
                )
                rows.append((i, b, t, c, z, *words))
            return rows

        arms = []

        def shape(n):
            for child in n.get("Plans", []):
                shape(child)
            if n.get("Join Type") == "Left":
                arms.append(n["Node Type"])

        for joins in ("hash", "nest"):
            db.execute("set local enable_hashjoin=" + ("on" if joins == "hash" else "off"))
            db.execute("set local enable_nestloop=" + ("off" if joins == "hash" else "on"))
            arms.clear()
            shape(db.execute("explain (format json) " + sql(), (1,)).fetchone()[0][0]["Plan"])
            assert len(arms) == 2, arms
            for lo in (1, 22, 8, None, 32, 9, 1):
                got = db.execute(sql(), (lo,), prepare=True, binary=True).fetchall()
                assert sorted(got) == expected(lo)
            for n in (0, 1, 7, 64, 65):
                got = db.execute(sql(limit=n), (1,)).fetchall()
                assert len(got) == min(30, n) and len(set(x[0] for x in got)) == len(got)
                assert all(row == expected(1)[row[0] - 1] for row in got)
            with db.cursor(name="probe_page_cur") as cur:
                cur.execute(sql(), (1,))
                assert sorted(cur.fetchmany(1) + cur.fetchmany(14) + cur.fetchall()) == expected(1)
            # Absent and present-but-null must follow different SQL branches.
            q = sql(",case when c.k is null then 1/(a.i-8) end")
            assert len(db.execute(q, (9,), prepare=True).fetchall()) == 22
            db.execute("savepoint probe_failure")
            try:
                db.execute(q, (8,), prepare=True).fetchall()
                raise AssertionError("missing raise")
            except psycopg.Error as e:
                assert e.sqlstate == "22012", e.sqlstate
                db.execute("rollback to savepoint probe_failure")
            db.execute("release savepoint probe_failure")
            assert sorted(db.execute(sql(), (1,), prepare=True).fetchall()) == expected(1)
        # Two negative controls. Filtering above the join and a duplicate
        # right table must keep the original multiplicity.
        assert sorted(db.execute(sql(post="and c.k is null"), (1,)).fetchall()) == [
            r for r in expected(1) if r[3] is None
        ]
        db.execute("create temporary table probe_page_dup(k int,z int)")
        db.execute(
            "insert into probe_page_dup select * from probe_page_c union all select * from probe_page_c"
        )
        rows = sorted(db.execute(sql(right="probe_page_dup", limit=64), (1,)).fetchall())
        assert rows == [r for r in expected(1) for _ in range(1 if r[3] is None else 2)]
    finally:
        db.execute("rollback")


if __name__ == "__main__":
    with psycopg.connect(autocommit=True, prepare_threshold=None) as c:
        run(c)
