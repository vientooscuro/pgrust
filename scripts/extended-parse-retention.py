"""Check raw parse retention and reanalysis after invalidation in extended protocol."""

from uuid import uuid4

import psycopg
from psycopg import pq


def check(db):
    def check_status(out, expected):
        if isinstance(expected, str):
            assert out.status == pq.ExecStatus.FATAL_ERROR
            assert out.error_field(pq.DiagnosticField.SQLSTATE) == expected.encode(), out.error_field(
                pq.DiagnosticField.SQLSTATE
            )
        else:
            assert out.status == expected, (out.status, out.error_field(pq.DiagnosticField.SQLSTATE))

    def expect(query, expected, args=()):
        out = db.pgconn.exec_params(query, list(args))
        check_status(out, expected)
        return out

    expect(b"  -- empty\n", pq.ExecStatus.EMPTY_QUERY)
    for invalid, state in [
        (b"select 1;select 2", "42601"),
        (b"select (", "42601"),
        (b"select $1::int + $2::int", "08P01"),
    ]:
        expect(invalid, state)
        assert expect(b"select 42", pq.ExecStatus.TUPLES_OK).get_value(0, 0) == b"42"

    name = ("tree_" + uuid4().hex).encode()
    a, b = (name + s for s in (b"_a", b"_b"))
    stmt = b"select k::int,coalesce(v,$2::text) from test_table where k>=$1::int order by k limit $3"

    def verify(i, prefix):
        args = [b"1", b"missing", b"2"]
        r = db.pgconn.exec_prepared(name, args)
        check_status(r, pq.ExecStatus.TUPLES_OK)
        assert r.ntuples == 2 and r.get_value(0, 0) == b"1" and r.get_value(1, 1) == b"missing"
        assert r.get_value(0, 1) == prefix, i
        assert expect(stmt, pq.ExecStatus.TUPLES_OK, args).get_value(0, 1) == prefix

    db.execute("begin")
    try:
        db.execute("set local statement_timeout='8s'")
        for schema, label in [(a, b"A"), (b, b"B")]:
            db.execute(b"create schema " + schema)
            db.execute(b"create table " + schema + b".test_table(k int primary key,v text)")
            db.execute(b"insert into " + schema + b".test_table values(1,'" + label + b"'),(2,null)")
        db.execute(b"set local search_path = " + a)
        check_status(db.pgconn.prepare(name, stmt), pq.ExecStatus.COMMAND_OK)
        for i in range(7):
            verify(i, b"A")
        db.execute(b"set local search_path = " + b)
        verify(7, b"B")
        db.execute("alter table test_table add column x int default 4")
        verify(8, b"B")
        db.execute("savepoint renamed")
        db.execute("alter table test_table rename column v to w")
        check_status(db.pgconn.exec_prepared(name, [b"1", b"abc", b"2"]), "42703")
        db.execute("rollback to savepoint renamed")
        verify(9, b"B")
        ids = b",".join([b"k+" + str(j).encode() + b" as k" + str(j).encode() for j in range(90)])
        query = b"select " + ids + b" from test_table where k=$1::int"
        wide = name + b"_wide"
        check_status(db.pgconn.prepare(wide, query), pq.ExecStatus.COMMAND_OK)
        for s in (b, a):
            db.execute(b"set local search_path = " + s)
            out = db.pgconn.exec_prepared(wide, [b"1"])
            check_status(out, pq.ExecStatus.TUPLES_OK)
            assert out.nfields == 90 and out.get_value(0, 89) == b"90"
        print("parse errors, named and unnamed, reanalysis, wide query and savepoint passed")
    finally:
        db.execute("rollback")


if __name__ == "__main__":
    with psycopg.connect(autocommit=True, prepare_threshold=None) as conn:
        check(conn)
