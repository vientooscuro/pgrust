"""Test ordered primary keys and the planner's small sorted-page cost."""
import json

import psycopg


def check(db):
    db.execute("begin")
    db.execute("create temporary table entries(id int primary key, val text)")
    db.execute("insert into entries select i, 'x' || i from generate_series(17, 1, -1) i")
    db.execute("analyze entries")
    db.execute("set local random_page_cost = 4")
    db.execute("set local seq_page_cost = 1")
    db.execute("set local cpu_operator_cost = 0.0025")

    def plan(stmt):
        p = db.execute("explain (format json) " + stmt).fetchone()[0][0]["Plan"]
        assert p["Node Type"] == "Limit"
        return p["Plans"][0]["Node Type"]

    page = "select id, val from entries order by id desc limit 5 offset 2"
    assert db.execute(page).fetchall() == [(i, f"x{i}") for i in range(15, 10, -1)]
    assert plan(page) == "Index Scan", plan(page)
    aliases = "select e.id as ident, e.id as row_id, e.id as id, e.val as val from entries e order by e.id limit "
    assert plan(aliases + "50") == "Index Scan", plan(aliases + "50")
    result = db.pgconn.exec_params(("explain (format json) " + aliases + "$1").encode(), [b"50"])
    assert json.loads(result.get_value(0, 0))[0]["Plan"]["Plans"][0]["Node Type"] == "Index Scan"
    assert db.execute(aliases + "50").fetchall() == [(i, i, i, f"x{i}") for i in range(1, 18)]
    db.execute("set local enable_indexscan = off")
    assert plan(page) == "Sort"
    db.execute("set local enable_indexscan = on")
    db.execute("set local random_page_cost = 100")
    assert plan(page) == "Sort"
    db.execute("set local random_page_cost = 4")
    assert plan("select id, val from entries order by val limit 7") == "Sort"
    assert plan("select id from entries order by id, val limit 2") == "Sort"
    db.execute("rollback")


if __name__ == "__main__":
    with psycopg.connect(autocommit=True) as conn:
        check(conn)
