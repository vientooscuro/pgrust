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
    db.execute("set local plan_cache_mode = force_generic_plan")
    db.execute("prepare ordered_page(bigint) as " + aliases + "$1")
    assert plan("execute ordered_page(5)") == "Index Scan"
    for bound, count in (("1", 1), ("0", 0), ("5", 5), ("null", 17), ("300", 17), ("3", 3)):
        assert db.execute(f"execute ordered_page({bound})").fetchall() == [
            (i, i, i, f"x{i}") for i in range(1, count + 1)
        ]
    db.execute("deallocate ordered_page")
    db.execute("set local enable_indexscan = off")
    db.execute("prepare no_index(bigint) as " + aliases + "$1")
    assert plan("execute no_index(2)") == "Sort"
    db.execute("deallocate no_index")
    assert plan(page) == "Sort"
    db.execute("set local enable_indexscan = on")
    db.execute("set local random_page_cost = 100")
    db.execute("prepare expensive_index(bigint) as " + aliases + "$1")
    assert plan("execute expensive_index(3)") == "Sort"
    db.execute("deallocate expensive_index")
    assert plan(page) == "Sort"
    db.execute("set local random_page_cost = 4")
    assert plan("select id, val from entries order by val limit 7") == "Sort"
    assert plan("select id from entries order by id, val limit 2") == "Sort"
    # An unselected sort key must stay out of both row data and metadata.
    db.execute("create temporary table hidden(id int, dropped int, label text, rank int)")
    db.execute("alter table hidden drop column dropped")
    db.execute("insert into hidden values (1, 'a', null), (2, 'b', -2147483648), (3, null, 2147483647), (4, 'd', 0)")
    db.execute("analyze hidden")
    for order, ids in (("desc nulls first", [1, 3, 4, 2]), ("asc nulls last", [2, 4, 3, 1])):
        for count, binary in ((2, True), (50, False)):
            c = db.execute(
                f"select id, label from hidden order by rank {order} limit %s", (count,), prepare=True, binary=binary
            )
            assert [(col.name, col.type_code) for col in c.description] == [("id", 23), ("label", 25)]
            assert c.fetchall() == [(v, {1: "a", 2: "b", 3: None, 4: "d"}[v]) for v in ids[:count]]
    db.execute("rollback")


if __name__ == "__main__":
    with psycopg.connect(autocommit=True) as conn:
        check(conn)
