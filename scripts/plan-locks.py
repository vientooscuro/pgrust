"""A saved statement must lock every subquery dependency in each transaction."""
import psycopg


def check(db):
    # The unused scalar output still needs a planner lock. Its relation
    # never appears in the executor plan when the condition is false.
    db.execute("create temporary table root_tbl(id int)")
    db.execute("create temporary table dep(v int)")
    db.execute("insert into root_tbl values (1)")
    db.execute("insert into dep values (19)")
    db.execute("""prepare nested(bool) as
        with r as (select a.id from (select id from root_tbl) a)
        select case when $1 then (select v from dep) else id end from r""")
    for value in (False, True, False):
        db.execute("begin")
        sql = "execute nested(" + ("true" if value else "false") + ")"
        assert db.execute(sql).fetchone() == (19 if value else 1,)
        n = db.execute("""select count(distinct relation) from pg_locks
            where pid = pg_backend_pid() and granted and mode='AccessShareLock'
                and relation in ('dep'::regclass, 'root_tbl'::regclass)""").fetchone()[0]
        assert n == 2, n
        db.execute("commit")
    # Resolve the same name to a different OID on reanalysis.
    db.execute("alter table dep rename to old_dep")
    db.execute("create temporary table dep(v int)")
    db.execute("insert into dep values (42)")
    db.execute("begin")
    assert db.execute("execute nested(true)").fetchone() == (42,)
    assert db.execute("""select count(*) from pg_locks where pid=pg_backend_pid()
        and relation='old_dep'::regclass and mode='AccessShareLock'""").fetchone() == (0,)
    db.execute("rollback")
    db.execute("deallocate nested")


if __name__ == "__main__":
    with psycopg.connect(autocommit=True) as db:
        check(db)
    print("saved plan relation lock checks passed")
