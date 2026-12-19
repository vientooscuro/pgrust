"""Price sparse unique probes. Use --reference on PostgreSQL."""
import sys

import psycopg


def label(i):
    k = i * 31 % 23600
    return None if i % 17 == 0 or i % 19 == 0 or k > 23551 else "x" * 72 + str(k)


def run(db, reference):
    db.execute("begin")
    try:
        db.execute("set local statement_timeout = '8s'")
        db.execute("set local max_parallel_workers_per_gather = 0")
        db.execute("set local random_page_cost = 4")
        db.execute("set local seq_page_cost = 1")
        db.execute("set local effective_cache_size = '4GB'")
        db.execute("create temp table facts(id int, topic int, ref int, pos int)")
        db.execute("create temp table dimension(id int primary key, title text)")
        db.execute("""insert into facts select i, i/406,
                    case when i % 17 = 0 then null when i % 19 = 0 then -1 else i * 31 % 23600 end,
                    -i from generate_series(0,20299) i""")
        db.execute("create index on facts(topic)")
        db.execute("insert into dimension select i, repeat('x', 72) || i::text from generate_series(0,23551) i")
        db.execute("analyze facts")
        db.execute("analyze dimension")
        sql = """select f.id, d.title, 1/(f.id - 0)
                 from facts f left join dimension d on f.ref = d.id
                 where f.topic=3 order by f.pos, f.id limit 50"""
        expected = [(i, label(i), 0) for i in range(1623, 1573, -1)]

        def check(kind):
            root = db.execute("explain (format json) " + sql).fetchone()[0][0]["Plan"]
            if not reference:
                sort = root["Plans"][0]
                join = sort["Plans"][0]
                path = root["Node Type"], sort["Node Type"], join["Node Type"]
                assert path == ("Limit", "Sort", kind), path
            assert db.execute(sql).fetchall() == expected

        check("Nested Loop")
        db.execute("savepoint bad")
        try:
            db.execute(sql.replace("f.id - 0", "f.id - 1222")).fetchall()
        except psycopg.errors.DivisionByZero:
            db.execute("rollback to bad")
        else:
            raise AssertionError("an error outside the page must remain visible before sorting")
        for setting, kind in (("effective_cache_size = 8", "Hash Join"),
                              ("enable_nestloop = off", "Hash Join"),
                              ("random_page_cost = 1", "Nested Loop")):
            db.execute("savepoint config")
            db.execute("set local " + setting)
            check(kind)
            db.execute("rollback to config")
            db.execute("release config")
        db.execute("alter table dimension drop constraint dimension_pkey")
        db.execute("alter table dimension add unique (id) deferrable initially deferred")
        db.execute("insert into dimension select * from dimension where id = (1623 * 31 % 23600)")
        assert db.execute(sql).fetchall() == expected[:1] + expected[:-1]
    finally:
        db.execute("rollback")


if __name__ == "__main__":
    with psycopg.connect(autocommit=True, prepare_threshold=None) as db:
        run(db, "--reference" in sys.argv[1:])
