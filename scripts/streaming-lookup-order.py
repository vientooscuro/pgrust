"""The chosen streaming page may replace its inner probe, not move its projection."""
import sys

import psycopg


def walk(plan):
    yield plan
    for child in plan.get("Plans", ()):
        yield from walk(child)


def check(db, reference):
    db.execute("begin")
    try:
        db.execute("set local statement_timeout = '10s'")
        db.execute("set local max_parallel_workers_per_gather = 0")
        db.execute("set local random_page_cost = 1")
        db.execute("create temporary table page_dim(id int primary key, k int)")
        db.execute("insert into page_dim select i,i / 125 from generate_series(0,999) i")
        db.execute("create index on page_dim(k)")
        db.execute("create temporary table page_labels(id int primary key, value text)")
        db.execute("insert into page_labels select i, repeat('x',90) || i::text from generate_series(0,12000) i")
        db.execute("create temporary table page_facts(id int primary key, d int, l1 int, l2 int)")
        db.execute("""insert into page_facts select i, i/64,
                       case when i % 13 <> 0 then i % 12561 end, i % 13131
                       from generate_series(0,63999) i""")
        for name in ("page_dim", "page_labels", "page_facts"):
            db.execute("analyze " + name)

        def label(key):
            return "x" * 90 + str(key) if key <= 12000 else None

        def page(fault, reverse=False, size=30):
            key, order = (2, "desc nulls first") if reverse else (5, "asc")
            query = f"""select f.id, 1 / (f.id - {fault}) as ratio, l.value, r.value
                from page_facts f join page_dim d on d.id=f.d
                left join page_labels l on l.id=f.l1 left join page_labels r on r.id=f.l2
                where d.k={key} order by f.id {order} limit {size} offset 3"""
            if not reference and size:
                p = db.execute("explain (format json) " + query).fetchone()[0][0]["Plan"]
                assert any(n["Node Type"] == "Sort" and
                           {c["Relation Name"] for c in walk(n) if "Relation Name" in c} == {"page_facts", "page_dim"}
                           for n in walk(p))
            return db.execute(query).fetchall()

        assert page(47999) == [
            (i, 0, label(i % 12561) if i % 13 else None, label(i % 13131)) for i in range(40003,40033)
        ]
        assert [r[0] for r in page(-1, True)] == list(range(23996, 23966, -1))
        assert page(23999, True, 0) == []
        # Preserve errors in the output and in rows read for the offset.
        for fault, reverse in ((40011, False), (23999, True)):
            db.execute("savepoint fault")
            try:
                page(fault, reverse)
            except psycopg.errors.DivisionByZero:
                db.execute("rollback to fault")
                db.execute("release fault")
            else:
                raise AssertionError("expected a division error")
        db.execute("delete from page_dim where k = 2")
        assert page("f.id", True) == []
    finally:
        db.execute("rollback")


if __name__ == "__main__":
    with psycopg.connect(autocommit=True, prepare_threshold=None) as db:
        check(db, "--reference" in sys.argv[1:])
