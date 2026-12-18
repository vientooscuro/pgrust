"""Check interleaved unnamed Parse messages on a disposable database."""
import struct
import uuid

import psycopg
from psycopg import pq


def rows(result):
    assert result.status == pq.ExecStatus.TUPLES_OK, result.error_message
    return [tuple(result.get_value(i, j) for j in range(result.nfields))
            for i in range(result.ntuples)]


def check(reader, writer):
    wire = reader.pgconn
    table = "public.slot_switch_" + uuid.uuid4().hex
    pick = f"select * from {table} where id = $1".encode()
    other = b"select $1::int + 7 as probe"

    def away():
        assert rows(wire.exec_params(other, [b"2"])) == [(b"9",)]

    def probe(key=b"1"):
        return rows(wire.exec_params(pick, [key]))

    def error(result, state):
        assert result.status == pq.ExecStatus.FATAL_ERROR
        assert result.error_field(pq.DiagnosticField.SQLSTATE) == state

    writer.execute(f"create table {table}(id int primary key, v text)")
    try:
        writer.execute(f"insert into {table} values (1, 'a'), (2, 'b')")
        assert probe() == [(b"1", b"a")]
        away()
        writer.execute(f"update {table} set v = 'c' where id = 1")
        assert probe() == [(b"1", b"c")]
        for k, expected in [(None, []), (b"2", [(b"2", b"b")]), (b"1", [(b"1", b"c")])]:
            away()
            assert probe(k) == expected

        away()
        writer.execute(f"alter table {table} add column n int default 17")
        assert probe() == [(b"1", b"c", b"17")]
        if not writer.execute("select rolsuper from pg_roles where rolname = current_user").fetchone()[0]:
            away()
            writer.execute(f"revoke select on {table} from current_user")
            error(wire.exec_params(pick, [b"1"]), b"42501")
            writer.execute(f"grant select on {table} to current_user")
            away()
            assert probe(b"2") == [(b"2", b"b", b"17")]

        # The same SQL needs different type analysis. Bind format and null
        # flags do not form part of Parse, so decode them on each execution.
        for oid, value, fmt, want in [(23, b"07", 0, b"7"), (25, b"07", 0, b"07"),
                                      (23, struct.pack("!i", -3), 1, b"-3"),
                                      (25, None, 0, None), (25, b"", 0, b"")]:
            away()
            out = wire.exec_params(b"select $1", [value], [oid], [fmt])
            assert rows(out) == [(want,)] and out.ftype(0) == oid
        for i in range(24):
            sql = f"select $1::int + {i}".encode()
            assert rows(wire.exec_params(sql, [b"3"])) == [(str(i + 3).encode(),)]
        assert probe() == [(b"1", b"c", b"17")]

        away()
        error(wire.prepare(b"", b"select ("), b"42601")
        error(wire.exec_prepared(b"", [b"1"]), b"26000")
        assert probe() == [(b"1", b"c", b"17")]
        # Simple Query discards the unnamed statement including its public
        # binding. A following Bind must never find a private cached source.
        assert rows(wire.exec_(b"select 1")) == [(b"1",)]
        error(wire.exec_prepared(b"", [b"1"]), b"26000")
        assert probe() == [(b"1", b"c", b"17")]
    finally:
        writer.execute(f"drop table {table}")


if __name__ == "__main__":
    with psycopg.connect(autocommit=True) as reader, psycopg.connect(autocommit=True) as writer:
        check(reader, writer)
