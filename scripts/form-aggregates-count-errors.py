"""A limited ordered correlated count only raises on the groups it reads."""
import psycopg


def check(db):
    db.execute("set local statement_timeout='4s'")
    db.execute("set local pgrust.gravity_unnest='contained'")
    db.execute("create temporary table subjects(id int primary key, flag bool)")
    db.execute("insert into subjects select i, i%17<>0 from generate_series(1,4000) i")
    db.execute("create temporary table observations(subject int, kind text, hidden bool, payload int)")
    db.execute("""insert into observations
        select i, case when j%5<>0 then 'a' end, case when j%7<>0 then j%6=0 end,
               case when j%3<>0 then i end
        from generate_series(1,1000) i cross join lateral generate_series(1, i%13) j""")
    db.execute("create index observation_subject on observations(subject)")
    db.execute("analyze observations")
    db.execute("analyze subjects")

    def query(at, page):
        return f"""select p.id from subjects p where p.id between 1 and 1100 and p.flag
          and (select count(1/(e.payload-{at})) from observations e
               where e.subject=p.id and e.kind='a' and not e.hidden) > 2
          order by p.id limit {page}"""

    def division_error(at, page):
        db.execute("savepoint division")
        try:
            db.execute(query(at, page)).fetchall()
        except psycopg.errors.DivisionByZero:
            db.execute("rollback to savepoint division")
        else:
            raise AssertionError("missing count argument error")

    division_error(1, 50)
    assert db.execute(query(1, 0)).fetchall() == []
    expected = [(i,) for i in range(1, 1001) if i%17 and
                sum(1 for j in range(1, i%13+1) if j%3 and j%5 and j%7 and j%6) > 2]
    assert db.execute(query(900, 50)).fetchall() == expected[:50]
    division_error(900, 4000)


with psycopg.connect(autocommit=True, prepare_threshold=None) as db:
    db.execute("begin")
    try:
        check(db)
    finally:
        db.execute("rollback")
print("ordered count error controls passed")
