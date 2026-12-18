"""Protocol checks for the unnamed plan slot on a disposable database."""
import struct

import psycopg
from psycopg import pq


def tuples(result):
    assert result.status == pq.ExecStatus.TUPLES_OK, result.error_message
    return [tuple(result.get_value(i, j) for j in range(result.nfields))
            for i in range(result.ntuples)]


def check(db):
    pg = db.pgconn

    def named(name, sql):
        # A simple query would discard the unnamed statement on its own.
        name = name.encode()
        result = pg.prepare(name, sql.encode())
        assert result.status == pq.ExecStatus.COMMAND_OK, result.error_message
        result = pg.exec_prepared(name, [])
        assert result.status == pq.ExecStatus.COMMAND_OK, result.error_message

    db.execute("create temporary table slot_items(id int primary key, t text)")
    db.execute("insert into slot_items values (1, 'a'), (2, 'b')")
    read = b"select * from slot_items where id = $1"
    for key, expected in [(b"1", [(b"1", b"a")]), (b"1", [(b"1", b"a")]),
                          (None, []), (b"2", [(b"2", b"b")])]:
        assert tuples(pg.exec_params(read, [key])) == expected
    named("change", "update slot_items set t = 'c' where id = 2")
    assert tuples(pg.exec_params(read, [b"2"])) == [(b"2", b"c")]
    named("reshape", "alter table slot_items add column extra int")
    assert tuples(pg.exec_params(read, [b"2"])) == [(b"2", b"c", None)]

    # The same Parse bytes can request different type OIDs and Bind formats.
    for oid, value, fmt, expected in [(23, b"01", 0, b"1"), (23, struct.pack("!i", 2), 1, b"2"),
                                      (25, b"01", 0, b"01"), (25, b"02", 1, b"02"),
                                      (25, None, 0, None), (25, b"", 0, b""),
                                      (25, b"a" * 8192, 0, b"a" * 8192)]:
        res = pg.exec_params(b"select $1", [value], [oid], [fmt])
        assert tuples(res) == [(expected,)] and res.ftype(0) == oid

    # Array bounds, nulls and numeric scale all survive specialization.
    bind = b"select $1::text[], $2::numeric"
    for pair in [(b"{}", b"1"), (b"{}", b"1"), (b"{a,NULL}", b"1.0"),
                 (b"{a,NULL}", b"1.00"), (b"{a,b}", b"1.00"),
                 (b"[2:3]={a,b}", b"1.00"), (b"{{a,b}}", b"-1.20"),
                 (None, b"NaN"), (b"{NULL}", None), (b"{" + b"a" * 4100 + b"}", b"0")]:
        assert tuples(pg.exec_params(bind, list(pair))) == [pair]
    wire = struct.pack("!iiiiii", 1, 1, 25, 2, 1, 1) + b"a" + struct.pack("!i", -1)
    for _ in range(2):
        res = pg.exec_params(bind, [wire, b"1.50"], [1009, 1700], [1, 0])
        assert tuples(res) == [(b"{a,NULL}", b"1.50")]

    by_text = b"select id from slot_items where t = $1"
    for value, expected in [(b"a", b"1"), (b"c", b"2"), (b"c", b"2")]:
        assert tuples(pg.exec_params(by_text, [value])) == [(expected,)]
    for mode in ["force_generic_plan", "force_custom_plan", "auto"]:
        named(mode, "set plan_cache_mode = " + mode)
        for key in [b"1", b"2"]:
            assert tuples(pg.exec_params(read, [key]))[0][0] == key

    # A new Parse must resolve unqualified names after a named command
    # changes the lookup path, even when the result descriptor is unchanged.
    db.execute("create temporary table pg_am(oid oid)")
    db.execute("insert into pg_temp.pg_am values (0)")
    probe = b"select oid from pg_am where oid = $1::oid"
    named("temp_first", "set search_path = pg_temp, pg_catalog")
    assert tuples(pg.exec_params(probe, [b"0"])) == [(b"0",)]
    named("catalog_first", "set search_path = pg_catalog, pg_temp")
    assert tuples(pg.exec_params(probe, [b"0"])) == []
    named("normal_path", "reset search_path")

    # A time literal is resolved during parse analysis. Each Parse must see
    # the new transaction time even if its SQL and bind value are identical.
    for _ in range(2):
        assert tuples(pg.exec_params(
            b"select 'now'::timestamptz = now(), $1::int", [b"1"])) == [(b"t", b"1")]

    # Re-decode relative time arguments on every Bind. Verify that the
    # entire 64-bit value and the column format participate in execution.
    for _ in range(2):
        assert tuples(pg.exec_params(
            b"select $1::timestamptz = now()", [b"now"])) == [(b"t",)]
    for n in (1, 1 + (1 << 32), 1):
        result = pg.exec_params(b"select $1::bigint", [str(n).encode()], result_format=1)
        assert tuples(result) == [(struct.pack("!q", n),)]
    for key in (1, 2, 3, 4, 5, 1, 2, 3):
        expected = [(b"1", b"a", None)] if key == 1 else [(b"2", b"c", None)] if key == 2 else []
        assert tuples(pg.exec_params(read, [str(key).encode()])) == expected

    # Protocol errors must never expose the previous statement.
    assert pg.prepare(b"", b"select (").status == pq.ExecStatus.FATAL_ERROR
    assert pg.exec_prepared(b"", [b"1"]).error_field(pq.DiagnosticField.SQLSTATE) == b"26000"
    assert tuples(pg.exec_params(read, [b"1"])) == [(b"1", b"a", None)]


if __name__ == "__main__":
    with psycopg.connect(autocommit=True) as conn:
        check(conn)
    print("unnamed plan protocol checks passed")
