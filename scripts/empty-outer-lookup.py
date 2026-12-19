"""A missing outer index key leaves its nested lookups unopened."""

from uuid import uuid4
import psycopg
from psycopg.types.numeric import Int4, Int8


def verify(db):
    src, target, seq = ("absent_" + uuid4().hex for _ in range(3))
    db.execute("begin")
    try:
        db.execute("set local statement_timeout='7s'")
        for method in ("hashjoin", "mergejoin", "bitmapscan", "indexonlyscan", "seqscan", "memoize"):
            db.execute(f"set local enable_{method}=off")
        db.execute(f"create table {src} (id integer primary key, ref integer, tag int, n int)")
        db.execute(f"create index on {src} (tag)")
        db.execute(f"create table {target} (id integer primary key, label text)")
        db.execute(f"create sequence {seq}")
        db.execute(f"insert into {src} values (1,1,3,11),(2,99,3,8),(3,null,4,0),(4,1,null,12)")
        db.execute(f"insert into {target} values (1,'alpha'),(2,'beta')")
        sql = f" from {src} s left join {target} t on t.id=s.ref "
        cols = "select s.id as key_id, t.label as target_name, s.n as n"
        fields = cols + sql

        def fetch(stmt, key, limit=12, binary=False, prepare=True):
            cur = db.execute(
                stmt, (None if key is None else Int4(key), Int8(limit)), binary=binary, prepare=prepare
            )
            assert [(c.name, c.type_code) for c in cur.description] == [
                ("key_id", 23),
                ("target_name", 25),
                ("n", 23),
            ]
            return cur.fetchall()

        def raises(stmt, key, limit, code):
            db.execute("savepoint failed")
            try:
                fetch(stmt, key, limit)
            except psycopg.Error as e:
                assert e.sqlstate == code, (code, e.sqlstate)
            else:
                raise AssertionError(code)
            finally:
                db.execute("rollback to savepoint failed")
                db.execute("release savepoint failed")

        for mode in ("force_generic_plan", "force_custom_plan"):
            db.execute("set local plan_cache_mode=" + mode)
            for col in ("id", "tag"):
                suffix = f" where s.{col}=%s::int order by s.id desc limit %s"
                stmt = fields + suffix
                computed = (
                    "select case when s.id > 0 then t.label else 'x' end::varchar(12) as title, "
                    "coalesce(s.n, 0)::bigint as amount, s.id as key_id"
                    + sql + suffix
                )
                hits = [("alpha", 11, 1)] if col == "id" else [(None, 8, 2), ("alpha", 11, 1)]
                for value in (13, None, 1 if col == "id" else 3, 13):
                    args = (None if value is None else Int4(value), Int8(12))
                    cur = db.execute(computed, args, binary=True, prepare=True)
                    assert [(c.name, c.type_code) for c in cur.description] == [
                        ("title", 1043), ("amount", 20), ("key_id", 23)
                    ]
                    assert cur.description[0].display_size == 12
                    assert cur.fetchall() == ([] if value in (13, None) else hits)
                want = [(1, "alpha", 11)] if col == "id" else [(2, None, 8), (1, "alpha", 11)]
                for binary in (False, True):
                    assert fetch(stmt, 13, binary=binary) == []
                    assert fetch(stmt, None, binary=binary) == []
                    assert fetch(stmt, 1 if col == "id" else 3, binary=binary) == want
                    assert fetch(stmt, 13, binary=binary) == []
                    assert fetch(stmt, 1 if col == "id" else 3, 0, binary=binary) == []
                    assert fetch(stmt, 1 if col == "id" else 3, 1, binary=binary) == want[:1]
                raises(stmt, 13, -1, "2201W")
            stmt = fields + "where s.id=%s::int limit %s"
            assert fetch(stmt, 13, prepare=False) == []
            db.execute("savepoint visible")
            db.execute(f"insert into {src} values (13,2,3,9)")
            assert fetch(stmt, 13) == [(13, "beta", 9)]
            db.execute(f"delete from {src} where id=13")
            assert fetch(stmt, 13) == []
            db.execute("rollback to savepoint visible")
            db.execute("release savepoint visible")
            assert fetch(stmt, 13) == []
            expr = stmt.replace("s.n as n", "(12/s.n)::int as n")
            assert fetch(expr, 13) == []
            raises(expr, 3, 1, "22012")
            assert fetch(expr, 2) == [(2, None, 1)]
            # No SRF, target or inner expression is demanded for a miss.
            counter = stmt.replace("s.n as n", f"nextval('{seq}')::int as n")
            assert fetch(counter, 13) == []
            assert fetch(counter, 1) == [(1, "alpha", 1 if mode == "force_generic_plan" else 2)]
            control = f"select count(*){sql}where s.id=%s::int limit %s"
            assert db.execute(control, (Int4(13), Int8(1))).fetchall() == [(0,)]
            assert db.execute(fields + "where s.id is null or s.id=1 limit 1").fetchall() == [
                (1, "alpha", 11)
            ]
        db.execute(f"alter table {src} enable row level security")
        db.execute(f"alter table {src} force row level security")
        active = db.execute(f"select row_security_active('{src}')").fetchone()[0]
        assert fetch(stmt, 1) == ([] if active else [(1, "alpha", 11)])
        db.execute(f"alter table {src} disable row level security")
        assert fetch(stmt, 1) == [(1, "alpha", 11)]
        print("outer miss, hit, duplicate, visibility, aliases, errors, effects and rls ok", int(active))
    finally:
        db.execute("rollback")


if __name__ == "__main__":
    with psycopg.connect(autocommit=True) as db:
        verify(db)
