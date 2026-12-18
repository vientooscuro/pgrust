"""Check a bounded sort on the preserved side of unique left joins."""

from uuid import uuid4

import psycopg
from psycopg.types.numeric import Int8


def check(db):
    prefix = "page_" + uuid4().hex
    source, names, flags = (prefix + x for x in ("_s", "_n", "_f"))
    db.execute("begin")
    try:
        db.execute("set local statement_timeout = '10s'")
        db.execute("set local enable_hashjoin = off")
        db.execute("set local enable_mergejoin = off")
        db.execute("set local enable_bitmapscan = off")
        db.execute("set local enable_indexonlyscan = off")
        db.execute("set local max_parallel_workers_per_gather = 0")
        db.execute(f"create table {source}(fk int, k int, label text)")
        db.execute(f"create table {names}(id int primary key, name text, f int)")
        db.execute(f"create table {flags}(id int primary key, b bool)")
        db.execute(f"insert into {names} select i, 'n' || i::text, i + 1 from generate_series(1,1200) i")
        db.execute(f"insert into {flags} select i, i%2=0 from generate_series(1,1200) i where i%7<>0")
        rows = [
            (None if i % 8 == 0 else (0 if i % 5 == 0 else i % 19 + 1), k, f"r{i}")
            for i, k in enumerate([None, 2147483647, -2147483648, *[(i * 17) % 79 - 39 for i in range(79)]])
        ]
        with db.cursor() as cur:
            cur.executemany(f"insert into {source} values (%s,%s,%s)", rows[:8])
        for table in (source, names, flags):
            db.execute("analyze " + table)
        # Preserve a sort above the joins while the heap grows past the limit.
        with db.cursor() as cur:
            cur.executemany(f"insert into {source} values (%s,%s,%s)", rows[8:])
        cols = "s.label, s.k, case when n.id is null then s.label else n.name end as answer, f.b"
        tables = f"from {source} s left join {names} n on s.fk=n.id left join {flags} f on f.id=n.f"
        stmt = f"select {cols} {tables}"
        plan = db.execute("explain (format json, costs off) " + stmt + " order by s.k limit 50").fetchone()[0][0][
            "Plan"
        ]
        assert plan["Node Type"] == "Limit"
        sort = plan["Plans"][0]
        assert sort["Node Type"] == "Sort", sort["Node Type"]
        node = sort["Plans"][0]
        for _ in range(2):
            assert (node["Node Type"], node["Join Type"], node["Inner Unique"]) == ("Nested Loop", "Left", True)
            node = node["Plans"][0]
        assert node["Node Type"] == "Seq Scan"

        def project(row):
            fk, k, label = row
            return (
                label,
                k,
                "n" + str(fk) if fk else label,
                None if not fk or (fk + 1) % 7 == 0 else (fk + 1) % 2 == 0,
            )

        for order in ("asc", "desc"):
            for nulls in ("first", "last"):
                query = stmt + f" order by s.k {order} nulls {nulls} limit %s"
                values = sorted(rows[1:], key=lambda r: r[1], reverse=order == "desc")
                values.insert(0 if nulls == "first" else len(values), rows[0])
                want = list(map(project, values))
                for mode in ("force_custom_plan", "force_generic_plan"):
                    db.execute("set local plan_cache_mode = " + mode)
                    for n in (1, 50, 64, 65, 0):
                        out = db.execute(query, (Int8(n),), prepare=True, binary=n % 2 == 0)
                        assert [c.name for c in out.description] == ["label", "k", "answer", "b"]
                        assert out.fetchall() == want[:n], (mode, n, order, nulls)
        # The checked projection must keep the heap and each probe alive
        # through text conversion, even when a lookup misses or the key is NULL.
        label = f"""select s.k, case when n.id is null then s.label else
                       coalesce(n.name,'') || ':' || s.k::text end
                  from {source} s left join {names} n on s.fk=n.id
                  order by s.k asc nulls first limit %s"""
        want = [
            (k, "n" + str(fk) + ":" + str(k) if fk else text)
            for fk, k, text in sorted(rows, key=lambda r: (r[1] is not None, r[1]))
        ]
        for n in (50, 1, 32, 64):
            assert db.execute(label, (Int8(n),), prepare=True, binary=n != 50).fetchall() == want[:n]
        # A join can discard early rows or supply the sort key itself.
        inner = f"select s.k, n.id from {source} s join {names} n on s.fk=n.id order by s.k limit 11"
        assert (
            db.execute(inner, (), prepare=True).fetchall()
            == sorted((k, fk) for fk, k, _ in rows if fk and k is not None)[:11]
        )
        right = f"select s.k, n.id from {source} s left join {names} n on s.fk=n.id"
        right += " order by n.id desc nulls last, s.k asc limit 17"
        assert (
            db.execute(right, (), prepare=True).fetchall()
            == sorted(((k, fk or None) for fk, k, _ in rows), key=lambda r: (-(r[1] or 0), r[0] is None, r[0]))[:17]
        )
        # A failure in an unselected row must still be raised by the join's projection.
        db.execute("savepoint arithmetic")
        try:
            db.execute(
                f"select s.k, case when s.k=2147483647 then (-2147483648)::int - n.id end {tables} order by s.k nulls first limit 50",
                (),
                prepare=True,
            )
        except psycopg.errors.NumericValueOutOfRange:
            db.execute("rollback to savepoint arithmetic")
        else:
            raise AssertionError("missing overflow")
        # Rebinding the same prepared plan must check the current heap size.
        top = stmt + " order by s.k asc nulls last limit %s"
        db.execute(f"insert into {source} select 2, -1000-i, repeat('x',80) from generate_series(1,1100) i")
        assert db.execute(top, (Int8(3),), prepare=True).fetchall() == [
            project(rows[2]),
            project((2, -2100, "x" * 80)),
            project((2, -2099, "x" * 80)),
        ]
    finally:
        db.execute("rollback")


if __name__ == "__main__":
    with psycopg.connect(autocommit=True) as conn:
        check(conn)
    print("Ordered left lookup checks passed")
