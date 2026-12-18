"""Targeted extended-protocol checks across small, compact and large copied statements."""

from hashlib import sha256
import psycopg
from psycopg import pq


def status(r, want):
    if isinstance(want, str):
        assert r.status == pq.ExecStatus.FATAL_ERROR
        assert r.error_field(pq.DiagnosticField.SQLSTATE) == want.encode()
    else:
        assert r.status == want, (r.status, r.error_field(pq.DiagnosticField.SQLSTATE))


def check(db):
    db.execute("begin")
    try:
        db.execute("set local statement_timeout='8s'")
        db.execute("create temporary table plan_width(id int primary key, v text)")
        db.execute("insert into plan_width values(1,'first'),(2,null),(3,'third')")
        conn = db.pgconn
        for width, mode in [(5, "auto"), (100, "force_custom_plan"), (256, "force_generic_plan")]:
            db.execute(f"set local plan_cache_mode={mode}")
            fields = []
            for j in range(width):
                if j % 3:
                    fields.append(f"coalesce(a.v,$2::text)||':{j}' as c{j}")
                else:
                    fields.append(f"(a.id+{j})::text as c{j}")
            sql = ("select " + ",".join(fields) + " from plan_width a where a.id >= $1::int order by a.id").encode()
            name = f"q_{width}".encode()
            status(conn.prepare(name, sql), pq.ExecStatus.COMMAND_OK)
            digest = sha256()

            def verify(result, lo, missing, v1="first"):
                status(result, pq.ExecStatus.TUPLES_OK)
                assert result.nfields == width and result.ntuples == 4 - lo
                labels = (None, v1, missing, "third")
                for i in range(lo, 4):
                    for j in range(width):
                        v = result.get_value(i - lo, j)
                        expected = (f"{labels[i]}:{j}" if j % 3 else str(i + j)).encode()
                        assert v == expected, (i, j)
                        digest.update(v)

            for lo, missing in [(1, "æ"), (2, None), (3, "x"), (1, "y")]:
                params = [str(lo).encode(), missing.encode() if missing is not None else None]
                if missing is None:
                    # Check both the null bitmap and a by-reference constant in every arm.
                    for result in (conn.exec_prepared(name, params), conn.exec_params(sql, params)):
                        status(result, pq.ExecStatus.TUPLES_OK)
                        assert result.ntuples == 2 and result.nfields == width
                        for j in range(width):
                            assert result.get_value(0, j) == (None if j % 3 else str(2 + j).encode())
                            assert result.get_value(1, j) == (f"third:{j}" if j % 3 else str(3 + j)).encode()
                else:
                    verify(conn.exec_prepared(name, params), lo, missing)
                    verify(conn.exec_params(sql, params), lo, missing)
            if width > 5:
                db.execute("savepoint moved")
                db.execute("alter table plan_width rename column v to hidden")
                status(conn.exec_prepared(name, [b"1", b"none"]), "42703")
                db.execute("rollback to savepoint moved")
                db.execute("savepoint new_generation")
                db.execute("alter table plan_width add column extra int")
                db.execute("update plan_width set v='new' where id=1")
                verify(conn.exec_prepared(name, [b"1", b"v"]), 1, "v", "new")
                db.execute("rollback to savepoint new_generation")
                verify(conn.exec_prepared(name, [b"1", b"z"]), 1, "z")
            db.execute("deallocate " + name.decode())
            print(width, mode, digest.hexdigest())
    finally:
        db.execute("rollback")


if __name__ == "__main__":
    with psycopg.connect(autocommit=True, prepare_threshold=None) as db:
        check(db)
