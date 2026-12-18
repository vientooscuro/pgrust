"""A gated empty plan can reject the entire WHERE clause without losing effects or dependencies."""
import psycopg

def setup(db):
    db.execute("begin")
    db.execute("set local statement_timeout='4s'")
    db.execute("create temporary table owners as select i as id from generate_series(1,4096) g(i)")
    db.execute("create temporary table members as select i as id,i%3 as category from generate_series(1,2048) g(i)")
    db.execute("create temporary table choices as select i as id from generate_series(1,29) g(i)")
    for tbl in ("owners","members","choices"):
        db.execute(f"analyze {tbl}")


def predicate(key="null::int"):
    return f"""
        case when o.id in (select id from choices where id={key})
            then exists (select 1 from members m where m.id=o.id and m.category=1)
            else exists (select 1 from members m where m.id=o.id and m.id in
                (select id from choices where id={key}))
        end
    """


def query(key="null::int"):
    return f"select o.id from owners o where o.id>0 and {predicate(key)}"


def explain(db,sql):
    return db.execute(f"explain (format json) {sql}").fetchone()[0][0]["Plan"]


def reads_owner(p):
    return p.get("Relation Name") == "owners" or any(reads_owner(c) for c in p.get("Plans", []))


def verify(db):
    sql = query()
    plan = explain(db, sql)
    assert plan["Node Type"] == "Result" and not reads_owner(plan)
    assert db.execute(sql).fetchall() == []
    assert db.execute(query("1")).fetchall() == [(1,)]
    # Target list values and NULL are observable outside a filter.
    value = db.execute(f"select {predicate()} from owners o where id=1")
    assert value.description[0].type_code == 16
    assert value.fetchall() == [(False,)]
    db.execute("set local plan_cache_mode=force_generic_plan")
    db.execute("prepare choices_for(integer) as " + query("$1"))
    assert db.execute("execute choices_for(null)").fetchall() == []
    assert db.execute("execute choices_for(1)").fetchall() == [(1,)]
    assert db.execute("execute choices_for(2)").fetchall() == []
    db.execute("deallocate choices_for")

    # A subquery that merely estimates few rows is not an empty relation.
    actual = query("2")
    assert reads_owner(explain(db, actual))
    assert db.execute(actual).fetchall() == []

    # Folding cannot hide a reachable exception or skip an initplan.
    raising = f"select id from owners o where 1/(o.id-o.id) = 0 and {predicate()}"
    assert reads_owner(explain(db, raising))
    db.execute("savepoint division")
    try:
        db.execute(raising).fetchall()
    except psycopg.errors.DivisionByZero:
        db.execute("rollback to savepoint division")
    else:
        raise AssertionError("the earlier qualifier must still raise")
    init = f"select id from owners o where (select count(*) from choices)>0 and {predicate()}"
    assert reads_owner(explain(db, init))
    assert db.execute(init).fetchall() == []
    volatile = f"select id from owners o where random()>0 and {predicate()}"
    assert reads_owner(explain(db, volatile))
    assert db.execute(volatile).fetchall() == []

    # WHERE can skip an input only if every lower operation is quiet.
    safe = f"select o.id,m.id from owners o left join members m on m.id=o.id where {predicate()}"
    assert not reads_owner(explain(db, safe))
    for other in (
        f"select o.id from owners o join members m on m.id=o.id and {predicate()}",
        f"select o.id,m.id from owners o left join members m on m.id=o.id and random()>0 where {predicate()}",
        f"select o.id,m.id from owners o left join members m on m.id=o.id and 1/(m.id-m.id)>0 where {predicate()}",
        f"select o.id,m.id from owners o left join lateral (select m.id from members m where o.id=m.id limit 1) m on true where {predicate()}",
        f"select o.id from owners o cross join generate_series(1,2) g where {predicate()}",
    ):
        assert reads_owner(explain(db, other))
    having = f"select o.id,count(1/(o.id-o.id)) from owners o group by o.id having {predicate()}"
    assert reads_owner(explain(db, having))
    db.execute("savepoint aggregate_error")
    try:
        db.execute(having).fetchall()
    except psycopg.errors.DivisionByZero:
        db.execute("rollback to savepoint aggregate_error")
    else:
        raise AssertionError("a false having clause hid an aggregate error")
    db.execute("savepoint inherited")
    db.execute("create temporary table other_owners () inherits (owners)")
    assert reads_owner(explain(db, sql))
    db.execute("rollback to savepoint inherited")

    # The subplans are no longer reached, but still require permissions.
    if not db.execute("select rolsuper from pg_roles where rolname=current_user").fetchone()[0]:
        db.execute("revoke select on choices from current_user")
        try:
            db.execute(sql).fetchall()
        except psycopg.errors.InsufficientPrivilege:
            pass
        else:
            raise AssertionError("an unused subplan lost its permission check")


if __name__ == "__main__":
    with psycopg.connect(autocommit=True, prepare_threshold=None) as db:
        setup(db)
        verify(db)
        db.execute("rollback")
    print("Empty predicate controls passed")
