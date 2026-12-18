"""Reuse earlier scalar aggregate output inside the final expression."""

import psycopg


def walk(node):
    yield node
    for c in node.get("Plans", []):
        yield from walk(c)


def check(db):
    db.execute("begin")
    db.execute("create temporary table clients (id int, sort int, status text)")
    db.execute("""insert into clients values
        (1,1,'open'), (2,2,null), (null,3,null), (3,4,null), (4,5,null), (1,6,'open')""")
    db.execute("create temporary table events (client int, id int, kind int, amount numeric)")
    db.execute("""insert into events values
        (1,1,1,12.25), (1,1,1,0.25), (1,3,2,3.5), (2,1,1,null), (4,3,1,3), (null,1,1,2)""")
    db.execute("create temporary table kinds (id int, active boolean)")
    db.execute("insert into kinds values (1,true),(3,true),(2,false)")
    db.execute("analyze clients")
    db.execute("analyze events")
    db.execute("analyze kinds")

    def sql(key="e.client=c.id", amount="e.amount", suffix="limit 5"):
        def agg(func, kind):
            return f"""(select {func} from events e left join kinds k on k.id=e.id
                where {key} and e.kind={kind} and k.active=true)"""

        count = agg("count(*)", 1)
        total = agg(f"sum({amount})", 1)
        late = agg(f"sum({amount})", 2)
        net = f"(coalesce({total},0)-coalesce({late},0))"
        return f'''select c.id, {count} as n, {net} as net,
            case when {count}>0 then {net}/{count} end as ratio
            from clients c order by c.sort {suffix}'''

    def sites(q):
        p = db.execute("explain (format json) " + q).fetchone()[0][0]["Plan"]
        return sum(node.get("Parent Relationship") == "SubPlan" for node in walk(p))

    q = sql()
    expected = [(1, 2, 9, 4.5), (2, 1, 0, 0), (None, 0, 0, None), (3, 0, 0, None), (4, 1, 3, 3)]
    assert db.execute(q).fetchall() == expected
    assert sites(q) == 3
    ordered = q.replace(
        "order by c.sort",
        "order by case when c.status in ('open','waiting') then 0 else 1 end, c.sort",
    )
    assert db.execute(ordered).fetchall() == [expected[0], expected[0], *expected[1:4]]
    assert sites(ordered) == 3

    db.execute("create temporary sequence calls")
    volatile = sql(amount="e.amount + 0*nextval('calls')")
    db.execute("create function pg_temp.keep(i int) returns int language sql immutable strict as 'select $1'")
    user = sql(key="pg_temp.keep(e.client)=c.id")
    hidden = q.replace("order by c.sort", "order by case when pg_temp.keep(c.id)=1 then 0 else 1 end")
    assert sites(hidden) == 7
    changed = "e.kind=2".join(q.rsplit("e.kind=1", 1))
    offset = sql(suffix="limit 4 offset 1")
    by_result = q.replace("order by c.sort", "order by ratio")
    for control in (volatile, user, changed, offset, by_result):
        assert sites(control) == 7
    assert db.execute(volatile).fetchall() == expected
    assert db.execute("select last_value from calls").fetchone()[0] == 10
    assert db.execute(offset).fetchall() == expected[1:]

    # The first zero divisor is in row three.
    zero = q.replace(">0 then", ">=0 then")
    assert db.execute(zero.replace("limit 5", "limit 2")).fetchall() == expected[:2]
    db.execute("savepoint fault")
    try:
        db.execute(zero).fetchall()
    except psycopg.errors.DivisionByZero:
        db.execute("rollback to savepoint fault")
    else:
        raise AssertionError("division by zero went unnoticed")

    db.execute("set local plan_cache_mode=force_generic_plan")
    db.execute("prepare report(int) as " + sql(key="e.client=c.id+$1"))
    a = db.execute("execute report(0)").fetchall()
    b = db.execute("execute report(8)").fetchall()
    c = db.execute("execute report(0)").fetchall()
    assert a == c == expected and all(row[1:] == (0, 0, None) for row in b)
    db.execute("deallocate report")

    # The original relation requirements stay on the inner page.
    if not db.execute("select rolsuper from pg_roles where rolname=current_user").fetchone()[0]:
        db.execute("revoke select on events from current_user")
        db.execute("grant select(client,id,kind) on events to current_user")
        db.execute("savepoint denied")
        try:
            db.execute(q).fetchall()
        except psycopg.errors.InsufficientPrivilege:
            db.execute("rollback to savepoint denied")
        else:
            raise AssertionError("missing column grant accepted")
        db.execute("grant select(amount) on events to current_user")
        assert db.execute(q).fetchall() == expected
    db.execute("rollback")


if __name__ == "__main__":
    with psycopg.connect(autocommit=True, prepare_threshold=None) as db:
        check(db)
    print("projected scalar checks passed")
