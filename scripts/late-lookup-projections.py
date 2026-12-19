"""Late lookups must preserve nullable literals, JSON predicates and pre-sort errors."""
from decimal import Decimal
from uuid import uuid4

import psycopg


def chain(db, query):
    plan = db.execute("explain (format json) " + query).fetchone()[0][0]["Plan"]
    path = []
    while True:
        path.append(plan["Node Type"])
        if "Plans" not in plan:
            return path
        plan = plan["Plans"][0]


def check(db):
    prefix = "late_" + uuid4().hex
    src, dim, tag = [prefix + suffix for suffix in ("_src", "_dim", "_tag")]
    db.execute("begin")
    try:
        db.execute("set local statement_timeout = '15s'")
        db.execute("set local max_parallel_workers_per_gather = 0")
        db.execute("set local enable_mergejoin = off")
        db.execute("set local enable_hashjoin = off")
        db.execute(f"create table {src}(k int, fk int, amount numeric, note text)")
        db.execute(f"create table {dim}(id int primary key, enabled bool, value text)")
        db.execute(f"create table {tag}(id int primary key, label text)")
        db.execute(
            f"insert into {src} select i, i % 1024, i * 1.25, "
            "case when i % 7 = 0 then 'plain' end from generate_series(6000,1,-1) i"
        )
        db.execute(
            f"insert into {dim} select i, i%3=0, case when i%5=0 then 'name' end "
            "from generate_series(1,1024) i where i%4<>0"
        )
        db.execute(f"insert into {tag} select i, 'key' from generate_series(1,1024) i where i%3=0")
        for table in (src, dim, tag):
            db.execute("analyze " + table)

        def query(result, marker="'present'::text"):
            return (
                f"select s.k, t.label, {result} from {src} s "
                f"left join (select id, enabled, value, {marker} as marker from {dim}) d on d.id=s.fk "
                f"left join {tag} t on t.id=d.id order by s.k limit 12"
            )

        cases = [
            ("literal", "coalesce(s.note,d.value,d.marker,'missing')"),
            (
                "predicate",
                "jsonb_build_array(jsonb_build_object('ok'::text, "
                "(case when d.enabled then 'y' when t.label is null then 'n' else 'skip' end) = 'y' and s.note is null))",
            ),
            ("numeric", "case when d.value='name' then s.amount else 0::numeric - s.amount end"),
        ]
        paths = {}
        for case, expr in cases:
            q = query(expr)
            paths[case] = chain(db, q)
            rows = db.execute(q, binary=True).fetchall()
            expected = []
            for k in range(1, 13):
                present = k % 4 != 0
                named = present and k % 5 == 0
                tagged = present and k % 3 == 0
                if case == "literal":
                    cell = "plain" if k % 7 == 0 else "name" if named else "present" if present else "missing"
                elif case == "predicate":
                    cell = [{"ok": tagged and k % 7 != 0}]
                else:
                    cell = Decimal(k) * Decimal("1.25") * (1 if named else -1)
                expected.append((k, "key" if tagged else None, cell))
            assert rows == expected, (case, rows)
        # A later row would raise in the pre-sort projection. The lookup
        # shortcut must not move that computation across the page boundary.
        for expr in ("jsonb_build_array((1/(s.k-5999))=0)", "case when s.k=5999 then 1/(s.k-5999) else 0 end"):
            q = query(expr)
            db.execute("savepoint late_error")
            try:
                db.execute(q).fetchall()
            except psycopg.errors.DivisionByZero:
                db.execute("rollback to savepoint late_error")
            else:
                raise AssertionError(("missing pre-sort error", chain(db, q)))
        # Only a literal placeholder is harmless. A computed value from
        # the nullable relation can fail when an otherwise later row joins.
        q = query("coalesce(d.marker, 'absent')", "coalesce((1/(id-1019))::text,'bad')")
        db.execute("savepoint marker_error")
        try:
            db.execute(q).fetchall()
        except psycopg.errors.DivisionByZero:
            db.execute("rollback to savepoint marker_error")
        else:
            raise AssertionError(("missing marker error", chain(db, q)))
        # Subtraction with a nonzero minuend is not a sign flip.
        db.execute(f"update {src} set amount = '-9e131071'::numeric where k = 5999")
        q = query("'9e131071'::numeric - s.amount")
        db.execute("savepoint numeric_error")
        try:
            db.execute(q).fetchall()
        except psycopg.errors.NumericValueOutOfRange:
            db.execute("rollback to savepoint numeric_error")
        else:
            raise AssertionError(("missing numeric overflow", chain(db, q)))
        for case, path in paths.items():
            assert path.count("Nested Loop") == 2 and path[-2:] == ["Sort", "Seq Scan"], (case, path)
    finally:
        db.execute("rollback")


if __name__ == "__main__":
    with psycopg.connect(autocommit=True) as conn:
        check(conn)
    print("late lookup expressions ok")
