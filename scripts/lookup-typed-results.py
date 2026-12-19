"""Exercise typed numeric operators and polymorphic JSONB on a bounded lookup."""

from decimal import Decimal
from uuid import uuid4

import psycopg
from psycopg.types.numeric import Int8


def check(db):
    src, dim = ("look_" + uuid4().hex for _ in range(2))
    db.execute("begin")
    try:
        db.execute("set local statement_timeout = '8s'")
        for node in ("mergejoin", "hashjoin", "seqscan", "bitmapscan", "indexonlyscan", "memoize"):
            db.execute(f"set local enable_{node} = off")
        db.execute(f"create table {src}(id int primary key, fk int, k int)")
        db.execute(f"create table {dim}(id int primary key, s text, f float8, n numeric, ok bool, j jsonb)")
        db.execute(f"insert into {src} values (1,1,6),(2,null,0),(3,3,0),(4,2,-5),(5,1,2147483647)")
        db.execute(f"""insert into {dim} values
                      (1,'ёж"ик',1.5,1.60,true,'[1,2]'),
                      (2,null,-2.5,-2.25,false,'null')""")
        db.execute(f"insert into {dim}(id) select i from generate_series(4,950) i")
        for t in (src, dim):
            db.execute(f"analyze {t}")
        page = f"from {src} x left join {dim} y on x.fk=y.id order by x.id limit %s"
        arith = f"""select x.id, y.f / 2::float8, y.f * 2::float8, y.f - 1::float8,
                    y.n+1::numeric, y.n-1::numeric, y.n=1.6, y.n<>1.6, y.n<1.6, y.n<=1.6,
                    y.n>1.6, y.n>=1.6, x.k/2, x.k+y.id {page}"""
        obj = f"""select x.id, jsonb_build_object('id', x.id, 's', y.s, 'id', y.id),
                    jsonb_build_array(x.k, y.ok), jsonb_build_array(y.s, y.n),
                    jsonb_build_array(jsonb_build_object('nested'::text, y.j), null, y.f),
                    case when y.id is null then jsonb_build_object()
                         else jsonb_build_object(y.id, y.s) end {page}"""
        expected = [
            (1, 0.75, 3.0, 0.5, Decimal("2.60"), Decimal(".60"), True, False, False, True, False, True, 3, 7),
            (2, *([None] * 11), 0, None),
            (3, *([None] * 11), 0, None),
            (
                4,
                -1.25,
                -5.0,
                -3.5,
                Decimal("-1.25"),
                Decimal("-3.25"),
                False,
                True,
                True,
                True,
                False,
                False,
                -2,
                -3,
            ),
        ]
        label = 'ёж"ик'
        objects = [
            (1, dict(id=1, s=label), [6, True], [label, 1.6], [dict(nested=[1, 2]), None, 1.5], {"1": label}),
            (2, dict(id=None, s=None), [0, None], [None, None], [dict(nested=None), None, None], {}),
            (3, dict(id=None, s=None), [0, None], [None, None], [dict(nested=None), None, None], {}),
            (4, dict(id=2, s=None), [-5, False], [None, -2.25], [dict(nested=None), None, -2.5], {"2": None}),
        ]
        for mode in ("force_generic_plan", "force_custom_plan"):
            db.execute("set local plan_cache_mode = " + mode)
            for count, binary in ((4, False), (1, True), (0, False), (4, True)):
                args = (Int8(count),)
                assert db.execute(arith, args, binary=binary, prepare=True).fetchall() == expected[:count]
                assert db.execute(obj, args, binary=binary, prepare=True).fetchall() == objects[:count]
        # The last argument of an inner array must not overwrite a previous sibling.
        for width in (8, 16, 17):
            expr = "y.id"
            for _ in range(2):
                expr = "jsonb_build_array(" + "x.k," * (width - 1) + expr + ")"
            row = db.execute(f"select x.id, {expr} {page}", (Int8(1),)).fetchone()
            assert row == (1, [6] * (width - 1) + [[6] * (width - 1) + [1]])
        for projection, n, code in (
            ("y.id, x.k + y.id", 5, "22003"),
            ("y.id, x.id / x.k", 2, "22012"),
            ("y.id, y.f / (y.f-y.f)", 1, "22012"),
            ("jsonb_build_object(y.id, x.id)", 2, "22023"),
        ):
            db.execute("savepoint expr_error")
            try:
                db.execute(f"select {projection} {page}", (Int8(n),)).fetchall()
            except psycopg.Error as exc:
                assert exc.sqlstate == code, (exc.sqlstate, code)
            else:
                raise AssertionError("missing error " + code)
            finally:
                db.execute("rollback to expr_error")
                db.execute("release expr_error")
    finally:
        db.execute("rollback")


if __name__ == "__main__":
    with psycopg.connect(autocommit=True, prepare_threshold=None) as conn:
        check(conn)
