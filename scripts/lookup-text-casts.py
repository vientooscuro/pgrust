"""Preserve text casts, strict calls and the error order on a short left lookup."""

import datetime
from decimal import Decimal
from uuid import uuid4

import psycopg
from psycopg.types.numeric import Int8


def check(db):
    src, dim = ("cast_" + uuid4().hex for _ in range(2))
    db.execute("begin")
    try:
        db.execute("set local statement_timeout='8s'")
        for node in ("mergejoin", "hashjoin", "seqscan", "bitmapscan", "indexonlyscan", "memoize"):
            db.execute(f"set local enable_{node}=off")
        db.execute(f"create table {src}(id int primary key, fk int)")
        db.execute(f"create table {dim}(id int primary key, n text, a text, b text, d date)")
        db.execute(f"alter table {dim} alter column b set storage external")
        db.execute(f"insert into {src} values (1,1),(2,2),(3,null),(4,4040),(5,3)")
        db.execute(f"""insert into {dim} values
            (1,'  -2','-6 hours','Привет','2024-02-28'),
            (2,'1','2 days 3 hours',repeat('ёж',4096),'2024-03-01'),
            (3,'bad','bad','bad','2024-03-01')""")
        db.execute(f"insert into {dim}(id) select i from generate_series(4,950) i")
        for rel in (src, dim):
            db.execute(f"analyze {rel}")
        page = f"from {src} x left join {dim} y on y.id=x.fk order by x.id limit %s"
        query = f"""select x.id, y.d - y.n::int, y.n::int, y.n::numeric,
            y.a::interval, substr(y.b,2,3), substr(y.b,1,2), coalesce(y.b)::text,
            case when x.id<>5 then y.n::int end {page}"""
        expected = [
            (
                1,
                datetime.date(2024, 3, 1),
                -2,
                Decimal(-2),
                datetime.timedelta(hours=-6),
                "рив",
                "Пр",
                "Привет",
                -2,
            ),
            (
                2,
                datetime.date(2024, 2, 29),
                1,
                Decimal(1),
                datetime.timedelta(days=2, hours=3),
                "жёж",
                "ёж",
                "ёж" * 4096,
                1,
            ),
            (3, *([None] * 8)),
            (4, *([None] * 8)),
        ]
        for mode in ("force_generic_plan", "force_custom_plan"):
            db.execute(f"set local plan_cache_mode={mode}")
            for n in (4, 0, 1, 4):
                assert db.execute(query, (Int8(n),), prepare=True, binary=True).fetchall() == expected[:n]
        # The bad fifth row is skipped by limit, then reached on the same prepared query.
        for expr, code in (
            ("y.n::int", "22P02"),
            ("y.n::numeric", "22P02"),
            ("y.a::interval", "22007"),
            ("substr(y.b,1,4-x.id)", "22011"),
        ):
            q = f"select x.id,{expr} {page}"
            assert len(db.execute(q, (Int8(4),), prepare=True).fetchall()) == 4
            db.execute("savepoint invalid")
            try:
                db.execute(q, (Int8(5),), prepare=True).fetchall()
            except psycopg.Error as exc:
                assert exc.sqlstate == code, (code, exc.sqlstate)
            else:
                raise AssertionError(code)
            finally:
                db.execute("rollback to invalid")
                db.execute("release invalid")
            assert len(db.execute(q, (Int8(1),), prepare=True).fetchall()) == 1
        q = f"""select x.id, case when x.id<>5 then y.n::int else 0 end,
              coalesce(y.n, 'missing') {page}"""
        assert db.execute(q, (Int8(5),)).fetchall()[-1] == (5, 0, "bad")
    finally:
        db.execute("rollback")


if __name__ == "__main__":
    with psycopg.connect(autocommit=True, prepare_threshold=None) as conn:
        check(conn)
    print("date subtraction, coercion, UTF-8 TOAST, lazy errors and parameter reuse ok")
