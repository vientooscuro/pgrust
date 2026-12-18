"""A CTE reader must run SQL functions on the backend that owns its catalog."""
import psycopg


def check(db):
    db.execute("begin")
    # A temporary input disables the parallel fill that exposed this bug.
    db.execute("create table cte_reader_probe(k int)")
    db.execute("insert into cte_reader_probe select i from generate_series(1,85000) s(i)")
    db.execute("analyze cte_reader_probe")
    db.execute("""
        create function pg_temp.cte_host(i int) returns int language sql stable
        as 'select i from (values (1)) t(j) where t.j = 1'
    """)
    prefix = "with v as materialized (select k from cte_reader_probe order by k desc limit 800) "
    rows = range(84201, 85001)
    assert db.execute(prefix + "select sum(pg_temp.cte_host(k)) from v").fetchone() == (sum(rows),)
    grouped = db.execute(prefix + """
        select k%3 as g, sum(pg_temp.cte_host(k)) from v group by k%3 order by g
    """).fetchall()
    assert grouped == [(i, sum(k for k in rows if k % 3 == i)) for i in range(3)]
    assert db.execute(prefix + "select sum(k) from v").fetchone() == (sum(rows),)
    db.execute("rollback")


if __name__ == "__main__":
    with psycopg.connect(autocommit=True) as db:
        check(db)
    print("CTE reader catalog checks passed")
