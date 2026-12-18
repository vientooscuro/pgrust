"""Check each Bind's limit, offset and input key with one generic plan."""
import struct
import uuid

import psycopg
from psycopg import pq


def check(db):
    wire = db.pgconn
    name = "limit_bind_" + uuid.uuid4().hex
    db.execute("begin")
    try:
        db.execute("set local plan_cache_mode = force_generic_plan")
        db.execute(f"create table {name}(id int primary key, k int, payload text)")
        db.execute(f"""insert into {name}
            select i, i % 2, i::text from generate_series(1, 64) i""")
        db.execute(f"analyze {name}")

        def prepare(tag, sql):
            result = wire.prepare(tag, sql.encode())
            assert result.status == pq.ExecStatus.COMMAND_OK, result.error_message

        def fetch(tag, values, binary=False):
            formats = [int(binary)] * len(values)
            args = [None if n is None else (struct.pack("!q", n) if binary else str(n).encode())
                    for n in values]
            result = wire.exec_prepared(tag, args, formats)
            assert result.status == pq.ExecStatus.TUPLES_OK, result.error_message
            return [int(result.get_value(i, 0)) for i in range(result.ntuples)]

        prepare(b"one", "select 17 limit $1 offset $2")
        assert fetch(b"one", [1, 0]) == [17]
        assert fetch(b"one", [0, 0]) == []
        assert fetch(b"one", [2, 1]) == []
        assert fetch(b"one", [1, 0], True) == [17]

        db.execute("set local enable_seqscan = off")
        prepare(b"walk", f"select id, payload from {name} order by id desc limit $1 offset $2")
        for binary in (False, True):
            for n, skip in ((1, 0), (7, 0), (50, 0), (3, 2), (0, 0), (None, 0),
                            (256, 0), (257, 0), (2**32 + 1, 0), (6, None), (2, 0)):
                expected = list(range(64, 0, -1))[skip or 0:][:n]
                assert fetch(b"walk", [n, skip], binary) == expected

        db.execute("set local enable_seqscan = on")
        db.execute("set local enable_indexscan = off")
        db.execute("set local enable_bitmapscan = off")
        prepare(b"heap", f"select id, k from {name} where k = $1::int limit $2")
        for key, n in ((1, 4), (1, 17), (0, 8), (None, 9), (1, 0), (0, None), (0, 1)):
            seen = fetch(b"heap", [key, n])
            assert len(seen) == len(set(seen)) == (0 if key is None else min(32, 32 if n is None else n))
            assert all(1 <= i <= 64 and i % 2 == key for i in seen)
        db.execute("set local enable_nestloop = off")
        db.execute("set local enable_mergejoin = off")
        db.execute("set local enable_indexonlyscan = off")
        db.execute(f"create table {name}_inner(id int primary key, k int)")
        db.execute(f"insert into {name}_inner values (11, 1), (12, 0), (13, 7)")
        db.execute(f"analyze {name}_inner")
        prepare(b"join", f"""select i.id, o.id
            from {name} o right join {name}_inner i on o.k = i.k
            where i.id = $1::int limit $2""")
        for key, n, count in ((11, 1, 1), (12, 12, 12), (11, 35, 32), (13, 8, 1),
                              (99, 9, 0), (None, 3, 0), (11, 0, 0), (12, 3, 3)):
            assert fetch(b"join", [key, n]) == [key] * count

        for bad, code in (([b"-1", b"0"], b"2201W"), ([b"1", b"-1"], b"2201X")):
            db.execute("savepoint negative_bound")
            result = wire.exec_prepared(b"walk", bad)
            assert result.status == pq.ExecStatus.FATAL_ERROR
            assert result.error_field(pq.DiagnosticField.SQLSTATE) == code
            db.execute("rollback to negative_bound")
        assert fetch(b"walk", [3, 0]) == [64, 63, 62]
    finally:
        db.rollback()


if __name__ == "__main__":
    with psycopg.connect(autocommit=True) as connection:
        check(connection)
