"""Check index-list invalidation across committed DDL on a disposable database."""
from contextlib import contextmanager
from uuid import uuid4

import psycopg


@contextmanager
def write_transaction(db):
    db.execute("begin read write")
    try:
        db.execute("set local lock_timeout = '2s'")
        yield
        db.execute("commit")
    except BaseException:
        db.execute("rollback")
        raise


def check(writer, reader):
    if not writer.autocommit or not reader.autocommit:
        raise ValueError("two autocommit connections required")
    name = "idxlist_" + uuid4().hex
    table = "public." + name
    index = name + "_v"
    statement = name + "_stmt"

    def oid(obj):
        return writer.execute(f"select to_regclass('{obj}')::oid", prepare=False).fetchone()[0]

    def absent():
        if oid(table) is not None or oid("public." + index) is not None:
            raise RuntimeError("unexpected test relation")

    def lock_own_table():
        writer.execute(f"lock table {table} in access exclusive mode")
        if not table_oid or oid(table) != table_oid:
            raise RuntimeError("test table identity changed")

    def replace_index(key):
        nonlocal index_oid
        with write_transaction(writer):
            lock_own_table()
            if not index_oid or oid("public." + index) != index_oid:
                raise RuntimeError("test index identity changed")
            writer.execute(f"drop index public.{index}")
            writer.execute(f"create index {index} on {table} {key}")
            new_oid = oid("public." + index)
            assert new_oid and new_oid != index_oid
        index_oid = new_oid

    def read(indexed):
        for query in (f"execute {statement}(101)", f"select id, v from {table} where v = 101"):
            plan = reader.execute(
                "explain (costs off, format json) " + query, prepare=False
            ).fetchone()[0][0]["Plan"]
            if indexed:
                assert plan["Node Type"] == "Index Scan" and plan["Index Name"] == index
            else:
                assert plan["Node Type"] == "Seq Scan" and "Index Name" not in plan
            assert reader.execute(query, prepare=False).fetchall() == [(1, 101)]

    absent()
    with write_transaction(writer):
        writer.execute(f"create table {table} (id int, v int)")
        writer.execute(f"insert into {table} values (1, 101), (2, 102), (3, null)")
        writer.execute(f"create index {index} on {table} (v)")
        table_oid, index_oid = oid(table), oid("public." + index)
        assert table_oid and index_oid
    try:
        reader.execute("set enable_seqscan = off")
        reader.execute("set enable_bitmapscan = off")
        reader.execute("set plan_cache_mode = force_generic_plan")
        reader.execute(f"prepare {statement}(int) as select id, v from {table} where v = $1")
        try:
            read(True)
            replace_index("(id)")
            read(False)
            replace_index("(v)")
            read(True)
        finally:
            reader.execute(f"deallocate {statement}")
    finally:
        with write_transaction(writer):
            lock_own_table()
            writer.execute(f"drop table {table}")
        absent()


if __name__ == "__main__":
    with psycopg.connect(autocommit=True) as writer, psycopg.connect(autocommit=True) as reader:
        check(writer, reader)
    print("Index invalidation checks passed")
