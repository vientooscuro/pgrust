"""Reuse a scalar SQL function's custom plan only while its inputs match."""
import sys

import psycopg


def check(db, verify_plans):
    db.prepare_threshold = None
    db.execute("begin")
    db.execute("create temporary table tags(id int primary key, tag text)")
    db.execute("insert into tags values (1,'aa'),(2,'bc'),(3,'aa')")
    db.execute("""create function pg_temp.by_tag(t text) returns int language sql stable as $$
        select sum(id)::int from tags where tag=t
    $$""")
    db.execute("prepare p as select pg_temp.by_tag('aa')")
    db.execute("set local client_min_messages=log")
    db.execute("set local debug_print_plan=on")
    plans = []
    db.add_notice_handler(lambda d: plans.append(True) if 'plan' in (d.message_primary or '').lower() else None)

    def execute():
        plans.clear()
        return db.execute("execute p", prepare=False).fetchone()[0]

    assert execute() == 4 and len(plans) >= 2
    assert execute() == 4
    if verify_plans:
        assert not plans, "replanned an identical bound function"
    db.execute("set local debug_print_plan=off")
    db.execute("insert into tags values (4,'aa')")
    assert execute() == 8
    for tag,value in [('bc',2), ('aa',8), ('aa',8), ('bc',2), (None,None), ('x' * 5000,None)]:
        assert db.execute("select pg_temp.by_tag(%s)",(tag,)).fetchone() == (value,)
    db.execute("alter table tags rename to tags_prev")
    db.execute("create temporary table tags(id int primary key, tag text)")
    db.execute("insert into tags values (9,'aa')")
    assert execute() == 9
    db.execute("savepoint changed")
    db.execute("update tags set tag = 'bc'")
    assert execute() is None
    db.execute("rollback to savepoint changed")
    assert execute() == 9
    db.execute("set local plan_cache_mode=force_custom_plan")
    db.execute("set local debug_print_plan=on")
    assert execute() == 9
    assert execute() == 9 and plans
    db.execute("deallocate p")
    db.execute("rollback")


if __name__ == "__main__":
    with psycopg.connect(autocommit=True) as db:
        check(db, "--reference" not in sys.argv[1:])
    print("SQL function plan checks passed")
