"""A correlated semijoin must read its probe's nested lookups on every rescan."""
import psycopg


def nodes(plan):
    yield plan
    for child in plan.get("Plans", []):
        yield from nodes(child)


def check(db):
    db.execute("begin")
    db.execute("set local statement_timeout = '4s'")
    db.execute("create temporary table states(id int)")
    db.execute("create temporary table events(id int primary key, state int)")
    db.execute("create temporary table mapping(id int primary key, owner int)")
    db.execute("insert into mapping select i,i from generate_series(1,1024) s(i)")
    db.execute("analyze mapping")
    db.execute("create temporary table links(owner int, event int)")
    db.execute("insert into states select i from generate_series(1,21) s(i)")
    db.execute("insert into events select i, case when i=4 then 3 when i=31 then null else i%32 end from generate_series(1,2048) s(i)")
    db.execute("insert into links select (i+1)/2,i from generate_series(1,2048) s(i)")
    db.execute("create index on links(owner)")
    db.execute("analyze states")
    db.execute("analyze events")
    db.execute("analyze links")
    sql = """
        select k,(select count(*) from states s where s.id in (
            select e.state from links l join events e on e.id=l.event where l.owner=(select m.owner from mapping m where m.id=k)
        )) from (values (1),(2),(16),(null),(0),(1)) t(k) order by k
    """
    expected = [(0, 0), (1, 2), (1, 2), (2, 1), (16, 0), (None, 0)]
    # A direct parameter is safe on the probe side of the cheaper right semijoin.
    direct = sql.replace("(select m.owner from mapping m where m.id=k)", "k")
    plain = db.execute("explain (analyze, timing off, format json) " + direct).fetchone()[0][0]["Plan"]
    assert any(p.get("Join Type") == "Right Semi" for p in nodes(plain))
    assert db.execute(direct).fetchall() == expected
    plan = db.execute("explain (analyze, timing off, format json) " + sql).fetchone()[0][0]["Plan"]
    assert any(p.get("Join Type") == "Semi" for p in nodes(plan))
    assert db.execute(sql).fetchall() == expected
    # A rescan must evaluate the scalar lookup again, including its errors.
    db.execute("savepoint bad_lookup")
    try:
        db.execute(sql.replace("m.owner from", "m.owner / (m.id - 2) from")).fetchall()
    except psycopg.errors.DivisionByZero:
        db.execute("rollback to bad_lookup")
    else:
        raise AssertionError("a later lookup should raise division by zero")
    db.execute("insert into states values (1),(null)")
    assert db.execute(sql).fetchall() == [(0, 0), (1, 3), (1, 3), (2, 1), (16, 0), (None, 0)]
    db.execute("rollback")


if __name__ == "__main__":
    with psycopg.connect(autocommit=True) as db:
        check(db)
    print("Correlated semi join checks passed")
