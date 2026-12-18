"""Only demand a CTE union arm if a reader reaches it, including lateral SRFs."""
import psycopg


def check(db):
    db.execute("begin")
    db.execute("create temporary table items(id int)")
    db.execute("insert into items values (1),(2),(3)")
    db.execute("create temporary sequence calls")
    db.execute("""create function pg_temp.items(i int) returns jsonb language sql stable as
        'select jsonb_agg(id order by id) from items where id >= i'""")
    db.execute("""create function pg_temp.fail(i int) returns jsonb language sql stable as
        'select jsonb_build_array(1/(i-i)) from items where id=i'""")

    def query(key, fallback, tail, guarded=True):
        guard = "where not exists (select 1 from current_rows)" if guarded else ""
        return f"""with m as materialized (select 1 as id),
            current_rows as materialized (
                select v from m,jsonb_array_elements(pg_temp.items(m.id)) f(v)
                where v::text::int={key}
            ), both_rows as materialized (
                select v from current_rows union all
                {fallback} {guard}
            ) {tail}"""

    fail = "select v from m, jsonb_array_elements(pg_temp.fail(m.id)) f(v)"
    fill = "select v from m, jsonb_array_elements(pg_temp.items(m.id)) f(v)"
    counted = "select to_jsonb(nextval('calls')) from m"
    first = "select v from both_rows limit 1"
    all_rows = "select v from both_rows"
    reread = "select (select v from both_rows limit 1), (select jsonb_agg(v) from both_rows)"
    assert db.execute(query(2, fail, first, False)).fetchall() == [(2,)]
    assert db.execute(query(2, fail, all_rows)).fetchall() == [(2,)]
    assert db.execute(query(4, fill, reread)).fetchall() == [(1, [1, 2, 3])]
    assert db.execute(query(2, fill, reread, False)).fetchall() == [(2, [2, 1, 2, 3])]
    assert db.execute(query(2, counted, first, False)).fetchall() == [(2,)]
    assert not db.execute("select is_called from calls").fetchone()[0]
    assert db.execute(query(4, counted, reread)).fetchall() == [(1, [1])]
    try:
        db.execute(query(4, fail, first)).fetchone()
    except psycopg.errors.DivisionByZero:
        pass
    else:
        raise AssertionError("expected the second arm to run")
    db.execute("rollback")


if __name__ == "__main__":
    with psycopg.connect(autocommit=True) as db:
        check(db)
    print("lazy union CTE checks passed")
