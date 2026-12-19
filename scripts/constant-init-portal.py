"""Synthetic checks for a one-row scalar InitPlan over the extended protocol."""

import json
import socket
import struct
from hashlib import sha256

import psycopg
from psycopg import pq


def packet(kind, body=b""):
    return kind + struct.pack("!I", len(body) + 4) + body


def read(s, n):
    data = bytearray()
    while len(data) < n:
        block = s.recv(n - len(data))
        if not block:
            raise EOFError("missing backend message")
        data.extend(block)
    return bytes(data)


def send(s, req, expected):
    s.sendall(req + packet(b"S"))
    result = []
    while True:
        tag = read(s, 1)
        length = struct.unpack("!I", read(s, 4))[0] - 4
        assert 0 <= length <= 65536
        body = read(s, length)
        if tag == b"E":
            raise AssertionError(next(x[1:] for x in body.split(b"\0") if x[:1] == b"C"))
        if tag == b"Z":
            assert body == b"T"
            assert b"".join(k for k, _ in result) == expected, [k for k, _ in result]
            return dict(result)
        if tag not in (b"S", b"N"):
            result.append((tag, body))


def wire(db):
    # The isolated test connection uses a plain socket. Only use it at a
    # ready-for-query boundary. Each message group also consumes Sync.
    assert not getattr(db.pgconn, "ssl_in_use", False)
    digest = sha256()
    with socket.fromfd(db.pgconn.socket, socket.AF_INET, socket.SOCK_STREAM) as s:
        s.settimeout(8)
        for name, fmt in [(b"", 1), (b"named", 0)]:
            stmt = b"scalar_wire"
            sql = b"""select (select '{"v":7}'::jsonb as inside_value) as "outside value" limit $1"""
            parse = packet(b"P", stmt + b"\0" + sql + b"\0\0\0")
            bind = packet(
                b"B",
                name
                + b"\0"
                + stmt
                + b"\0"
                + struct.pack("!HHI", 0, 1, 1)
                + b"1"
                + struct.pack("!HH", 1, fmt),
            )
            describe = packet(b"D", b"P" + name + b"\0")
            close_stmt = packet(b"C", b"S" + stmt + b"\0")
            close_portal = packet(b"C", b"P" + name + b"\0")

            def execute(n):
                return packet(b"E", name + b"\0" + struct.pack("!I", n))

            info = send(s, parse + bind + describe, b"12T")
            # Closing the prepared statement cannot release this portal's Const.
            again = send(s, close_stmt + describe + execute(1), b"3TDs")
            assert again[b"T"] == info[b"T"]
            desc = b"\0\1outside value\0" + struct.pack("!IhIhih", 0, 0, 3802, -1, -1, fmt)
            assert info[b"T"] == desc
            row = again[b"D"]
            assert struct.unpack("!HI", row[:6]) == (1, len(row) - 6)
            assert not fmt or row[6] == 1
            assert json.loads(row[6 + fmt :]) == {"v": 7}
            end = send(s, execute(0) + close_portal, b"C3")
            assert end[b"C"] == b"SELECT 0\0"
            digest.update(desc + row + end[b"C"])
    print("wire", digest.hexdigest())


def contract(db):
    p = db.pgconn

    def prepare(sql):
        assert p.prepare(b"scalar_bound", sql.encode()).status == pq.ExecStatus.COMMAND_OK

    def result(*values, expected, alias=b"v", oid=23, fmt=0):
        args = [None if v is None else str(v).encode() for v in values]
        r = p.exec_prepared(b"scalar_bound", args, result_format=fmt)
        assert r.status == pq.ExecStatus.TUPLES_OK, r.error_field(pq.DiagnosticField.SQLSTATE)
        assert (r.nfields, r.fname(0), r.ftype(0), r.fformat(0)) == (1, alias, oid, fmt)
        assert [r.get_value(i, 0) for i in range(r.ntuples)] == expected

    def fail(code, *values):
        db.execute("savepoint scalar_failure")
        try:
            r = p.exec_prepared(b"scalar_bound", [str(v).encode() for v in values])
            assert r.status == pq.ExecStatus.FATAL_ERROR
            assert r.error_field(pq.DiagnosticField.SQLSTATE) == code
        finally:
            db.execute("rollback to scalar_failure")
            db.execute("release scalar_failure")

    def finish():
        db.execute("deallocate scalar_bound")

    for mode in ("force_custom_plan", "force_generic_plan"):
        db.execute("set local plan_cache_mode=" + mode)
        prepare("""select (select '{"v":7}'::jsonb as z) as v limit $1""")
        for n in (1, 0, None, 17):
            result(n, expected=[] if n == 0 else [b'{"v": 7}'], oid=3802)
        fail(b"2201W", -1)
        result(1, expected=[b'\1{"v": 7}'], oid=3802, fmt=1)
        finish()
        prepare("select (select null::integer) as v limit $1 offset $2")
        for n, offset in [(1, 0), (1, 1), (None, 0), (0, 0), (1, None)]:
            result(n, offset, expected=[] if n == 0 or offset else [None])
        fail(b"2201X", 1, -1)
        finish()
        prepare("select (select $2::int) as v limit $1")
        result(1, 41, expected=[b"41"])
        result(2, None, expected=[None])
        result(1, -3, expected=[b"-3"])
        finish()
        prepare("select (select 12.30::numeric(5,2) as inner_label) as n limit $1")
        result(1, expected=[b"12.30"], alias=b"n", oid=1700)
        finish()

    # A filtered inner Result yields NULL, an outer filter yields no rows.
    for sql, expected in [
        ("select (select 7 where false) as v limit $1", [None]),
        ("select (select 7) as v where false limit $1", []),
        ("select 7 as v where false limit $1", []),
    ]:
        prepare(sql)
        result(1, expected=expected)
        finish()
    prepare("select (select x from (values (1),(2)) t(x)) as v limit $1")
    result(0, expected=[])
    fail(b"21000", 1)
    finish()
    db.execute("create temporary sequence scalar_seq")
    prepare("select (select nextval('pg_temp.scalar_seq')) as v limit $1")
    for n, val in [(0, []), (1, [b"1"]), (1, [b"2"])]:
        result(n, expected=val, oid=20)
    finish()
    # Respect both owner RLS and an isolated harness role that bypasses it.
    db.execute("create temporary table scalar_source(i int)")
    db.execute("insert into pg_temp.scalar_source values(8)")
    prepare("select (select i from pg_temp.scalar_source) as v limit $1")
    result(1, expected=[b"8"])
    db.execute("alter table pg_temp.scalar_source enable row level security")
    db.execute("alter table pg_temp.scalar_source force row level security")
    active = db.execute("select row_security_active('pg_temp.scalar_source')").fetchone()[0]
    result(1, expected=[None if active else b"8"])
    if active:
        db.execute("set local row_security=off")
        fail(b"42501", 1)
        db.execute("set local row_security=on")
    db.execute("alter table pg_temp.scalar_source disable row level security")
    db.execute("update pg_temp.scalar_source set i=20")
    result(1, expected=[b"20"])
    finish()
    print("generic, custom, aliases, jsonb, null, bounds, errors, volatile ok, rls active", int(active))


def main():
    with psycopg.connect(autocommit=True, prepare_threshold=None) as db:
        db.execute("begin")
        try:
            db.execute("set local statement_timeout='8s'")
            contract(db)
            wire(db)
        finally:
            db.execute("rollback")


if __name__ == "__main__":
    main()
