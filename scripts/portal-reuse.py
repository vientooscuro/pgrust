"""Exercise repeated Bind and nested SQL calls across statement boundaries."""
import struct

import psycopg
from psycopg import pq


def check(db):
    pg = db.pgconn
    db.execute("create temporary table hits(id int primary key, amount int)")
    db.execute("insert into hits select x, 2 * x from generate_series(1, 64) x")
    db.execute("""create function pg_temp.total(k int) returns bigint language sql stable as $$
        select sum(amount) from hits where id <= k
    $$""")
    db.execute("analyze hits")

    def command(name, sql):
        stmt = name.encode()
        assert pg.prepare(stmt, sql.encode()).status == pq.ExecStatus.COMMAND_OK
        result = pg.exec_prepared(stmt, [])
        assert result.status == pq.ExecStatus.COMMAND_OK, (name, result.error_message)

    query = b"""select count(*), sum(amount), pg_temp.total($1)
        from hits where id <= $1::int"""
    values = [None] + [2 * i for i in range(1, 65)]

    prepared = False

    def read(k, binary=0, replacement=0):
        args = [None if k is None else str(k).encode()]
        if prepared:
            result = pg.exec_prepared(b"rollup", args, result_format=binary)
        else:
            result = pg.exec_params(query, args, result_format=binary)
        assert result.status == pq.ExecStatus.TUPLES_OK, result.error_message
        assert result.ntuples == 1 and result.nfields == 3
        row = tuple(result.get_value(0, i) for i in range(3))
        total = sum(values[1:k + 1]) if k else None
        for_total = total + replacement if total is not None else None
        expected = (k or 0, total, for_total)
        encoded = tuple(None if v is None else struct.pack("!q", v) if binary else str(v).encode()
                        for v in expected)
        assert row == encoded, (row, encoded)

    for k in (10, 10, 10, 12, 12, 12, None, None, 10):
        read(k)
    command("modify", "update hits set amount = amount + 9 where id = 3")
    values[3] += 9
    read(10, 1)
    read(10)
    command("trx", "begin")
    command("save", "savepoint before_write")
    command("modify_again", "update hits set amount = -1 where id = 3")
    before = values[3]
    values[3] = -1
    read(10)
    command("undo", "rollback to savepoint before_write")
    values[3] = before
    read(10)
    command("finish", "commit")
    read(10)
    command("generic", "set plan_cache_mode = force_generic_plan")
    assert pg.prepare(b"rollup", query).status == pq.ExecStatus.COMMAND_OK
    prepared = True
    for k in (10, 10, 8, 0, None, 16, 16):
        read(k, 1)
    command("replace", """create or replace function pg_temp.total(k int) returns bigint language sql stable as $$
        select sum(amount) + 11 from hits where id <= k
    $$""")
    read(16, replacement=11)
    read(16, 1, 11)
    command("clear", "discard plans")
    read(16, replacement=11)
    command("abort_start", "begin")
    read(16, replacement=11)
    command("abort_end", "rollback")
    read(16, replacement=11)


if __name__ == "__main__":
    with psycopg.connect(autocommit=True) as conn:
        check(conn)
    print("Repeated portal and nested function checks passed")
