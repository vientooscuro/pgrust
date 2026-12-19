"""Check wide branch projections, numeric conversion and timestamp/date comparisons."""

from uuid import uuid4

import psycopg
from psycopg.types.numeric import Int8


def check(db):
    src, dim = ("branch_" + uuid4().hex for _ in range(2))
    db.execute("begin")
    try:
        db.execute("set local statement_timeout = '6s'")
        for node in ("mergejoin", "hashjoin", "seqscan", "bitmapscan", "indexonlyscan", "memoize"):
            db.execute(f"set local enable_{node} = off")
        db.execute(f"create table {src}(id int primary key, fk int)")
        db.execute(f"create table {dim}(id int primary key, n numeric, t timestamptz, d date)")
        db.execute(f"insert into {src} values (1,1),(2,2),(3,null),(4,4040),(5,3)")
        db.execute(f"""insert into {dim} values
                    (1, 1.25,'2024-03-10 00:00:00+00','2024-03-10'),
                    (2,-1.25,'2024-03-10 06:00:00+00','2024-03-10'),
                    (3, 5e400::numeric, null, '2024-03-10')""")
        db.execute(f"insert into {dim}(id) select i from generate_series(4,950) i")
        for rel in (src, dim):
            db.execute(f"analyze {rel}")
        page = f"from {src} x left join {dim} y on x.fk=y.id order by x.id limit %s"
        cmp = ", ".join("y.t " + op + " y.d" for op in ("<", "<=", "=", ">=", ">", "<>"))
        q = f"select x.id, y.n::float8, {cmp} {page}"
        for plan in ("force_generic_plan", "force_custom_plan"):
            db.execute(f"set local plan_cache_mode = {plan}")
            for zone in ("UTC", "America/New_York", "UTC"):
                db.execute("set local timezone = '" + zone + "'")
                same = zone == "UTC"
                assert db.execute(q, (Int8(4),), prepare=True, binary=True).fetchall() == [
                    (1, 1.25, not same, True, same, same, False, not same),
                    (2, -1.25, False, False, False, True, True, True),
                    (3, *([None] * 7)),
                    (4, *([None] * 7)),
                ]
        for n in (8, 9, 32, 33):
            when = " ".join(f"when x.id={i} then y.id" for i in range(n, 0, -1))
            disj = " or ".join(f"x.id>{i + 60}" for i in range(n - 1))
            conj = " and ".join(f"x.id<{i + 60}" for i in range(n - 1))
            values = ", ".join(["y.id"] * (n - 1) + ["x.id"])
            q = f"""select x.id, case {when} else 1/(x.id-1) end, {disj} or y.id=1,
                   {conj} and y.id=1, coalesce({values}) {page}"""
            assert db.execute(q, (Int8(4),)).fetchall() == [
                (1, 1, True, True, 1),
                (2, 2, False, False, 2),
                (3, None, None, None, 3),
                (4, None, None, None, 4),
            ]
        db.execute("savepoint overflow")
        try:
            db.execute(f"select x.id,y.n::float8 {page}", (Int8(5),)).fetchall()
        except psycopg.Error as exc:
            assert exc.sqlstate == "22003", exc.sqlstate
        else:
            raise AssertionError("missing numeric overflow")
        finally:
            db.execute("rollback to overflow")
            db.execute("release overflow")
    finally:
        db.execute("rollback")


if __name__ == "__main__":
    with psycopg.connect(autocommit=True, prepare_threshold=None) as conn:
        check(conn)
