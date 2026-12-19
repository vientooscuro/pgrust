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
        db.execute(f"create table {names}(id int primary key, name text, f int, stamp timestamptz)")
        db.execute(f"create table {flags}(id int primary key, b bool)")
        db.execute(
            f"insert into {names} select i, 'n' || i::text, i + 1, timestamptz '2026-01-01 14:00:00+00' from generate_series(1,1200) i"
        )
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
        tables = f"from {source} s left join {names} n on s.fk=n.id left join {flags} f on f.id=n.f"
        db.execute("set local timezone = 'UTC'")
        computed = "case when s.k=2147483647 then ((-2147483648)::int - n.id)::text when n.id is null then s.label else ('x' || coalesce(n.name,'') || '-' || n.id::text || '-' || s.label || ':' || n.name || ':' || s.label || ':' || n.id::text || ':' || date_part('hour', n.stamp)::int::text) end"
        cols = f"s.k, n.name, {computed} as answer, f.b"
        stmt = f"select {cols} {tables} order by s.k asc nulls first limit "
        node = db.execute("explain (format json, costs off) " + stmt + "50").fetchone()[0][0]["Plan"]
        path = []
        while True:
            path.append(node["Node Type"])
            if not node.get("Plans"):
                break
            node = node["Plans"][0]
        assert path == ["Limit", "Result", "Sort", "Nested Loop", "Nested Loop", "Seq Scan"], path

        def expected(row, hour):
            fk, k, label = row
            if not fk:
                return k, None, label, None
            name = "n" + str(fk)
            text = f"x{name}-{fk}-{label}:{name}:{label}:{fk}:{hour}"
            flag = (fk + 1) % 2 == 0 if (fk + 1) % 7 else None
            return k, name, text, flag

        ordered = sorted(rows, key=lambda r: (r[1] is not None, r[1]))
        for mode in ("force_custom_plan", "force_generic_plan"):
            db.execute("set local plan_cache_mode=" + mode)
            for zone, hour in (("UTC", 14), ("Europe/Moscow", 17)):
                db.execute("set local timezone='" + zone + "'")
                for size in (1, 50, 6):
                    c = db.execute(stmt + "%s", (Int8(size),), prepare=True, binary=size != 6)
                    assert [x.name for x in c.description] == ["k", "name", "answer", "b"]
                    assert c.fetchall() == [expected(r, hour) for r in ordered[:size]], (mode, zone, size)
        # The result expression is above Sort and only sees rows fetched by Limit.
        # Keep the cheap columns below the sort and the expensive one above.
        mixed = stmt.replace("s.k, n.name,", "s.k, n.name, coalesce(n.name,s.label) || '#' as code,")
        node = db.execute("explain (verbose, format json, costs off) " + mixed + "50").fetchone()[0][0]["Plan"]
        result = node["Plans"][0]
        assert result["Node Type"] == "Result"
        source_cols = result["Plans"][0]["Plans"][0]["Output"]
        assert any("coalesce" in expr.lower() for expr in source_cols)
        assert all("date_part" not in expr.lower() for expr in source_cols)
        for size in (50, 3):
            cur = db.execute(mixed + "%s", (Int8(size),), prepare=True, binary=size == 3)
            assert [col.name for col in cur.description] == ["k", "name", "code", "answer", "b"]
            wanted = []
            for r in ordered[:size]:
                k, name, answer, flag = expected(r, 17)
                wanted.append((k, name, (name or r[2]) + "#", answer, flag))
            assert cur.fetchall() == wanted

        # Text comparison in a cheap column below Sort. Keep NULL as NULL.
        for mode in ("force_custom_plan", "force_generic_plan"):
            db.execute("set local plan_cache_mode=" + mode)
            for collation in ("", ' collate "C"', ' collate "POSIX"'):
                expr = f"n.name{collation}"
                text = stmt.replace("s.k, n.name,", f"s.k, n.name, {expr} = 'n4' as eq, {expr} <> 'n4' as ne,")
                for size in (50, 3):
                    c = db.execute(text + "%s", (Int8(size),), prepare=True, binary=size == 3)
                    want = []
                    for r in ordered[:size]:
                        k, name, answer, flag = expected(r, 17)
                        want.append((k, name, name and name == "n4", name and name != "n4", answer, flag))
                    assert c.fetchall() == want, (mode, collation, size)
        db.execute("set local plan_cache_mode=force_generic_plan")
        # A constant JSON key permits the early sort. A key or an argument
        # that can fail only on the excluded row must not be skipped.
        for value, sqlstate in (
            ("jsonb_build_object(case when s.k = 2147483647 then null::text else 'k'::text end, s.k)", "22023"),
            ("jsonb_build_object('k'::text, s.k - (-1))", "22003"),
            ("1 / case when s.k = 2147483647 then 0 else 1 end", "22012"),
            (r"case when s.k = 2147483647 then s.label like e'\\' else false end", "22025"),
        ):
            db.execute("savepoint excluded")
            try:
                db.execute(mixed.replace("as code,", f"as code, {value} as probe,") + "1", (), prepare=True)
            except psycopg.Error as exc:
                assert exc.sqlstate == sqlstate, (sqlstate, exc.sqlstate)
                db.execute("rollback to savepoint excluded")
            else:
                raise AssertionError(("missing error on excluded row", sqlstate))

        pattern = mixed.replace("as code,", "as code, case when s.label like 'r%%' then 1 else 0 end as prefix,")
        data = db.execute(pattern + "4", (), prepare=True).fetchall()
        assert len(data) == 4 and all(row[3] == 1 for row in data)

        # The excluded INT_MAX row must raise before sorting if this extra column exists.
        fail = mixed.replace("as code,", "as code, s.k - (-1) as checked,")
        db.execute("savepoint early_overflow")
        try:
            db.execute(fail + "1", (), prepare=True)
        except psycopg.errors.NumericValueOutOfRange:
            db.execute("rollback to savepoint early_overflow")
        else:
            raise AssertionError("missing overflow in pre-sort column")
        db.execute("savepoint bad_key")
        try:
            db.execute(stmt.replace("asc nulls first", "desc nulls last") + "4", (), prepare=True)
        except psycopg.errors.NumericValueOutOfRange:
            db.execute("rollback to savepoint bad_key")
        else:
            raise AssertionError("missing overflow in the first row")
    finally:
        db.execute("rollback")


if __name__ == "__main__":
    with psycopg.connect(autocommit=True) as conn:
        check(conn)
    print("Post-sort projection checks passed")
