"""Check bounded heap sorts against a complete ordering of the same rows."""
import psycopg
from psycopg.types.string import TextLoader


def check(db):
    db.adapters.register_loader("timestamptz", TextLoader)
    db.execute("begin")
    db.execute("set local statement_timeout = '10s'")
    db.execute("""
        create temporary table task_page (
            event_at timestamptz, title text, start_at timestamptz, stage int,
            flag text, owner_id int, priority int, parent_id int,
            label text, other_id int, edited_by int, edited_at timestamptz,
            hidden bool, id int)
    """)
    db.execute("""
        insert into task_page
        select case when i % 13 = 1 then now() end,
            case when i % 7 <> 1 then repeat('a', i % 257) end,
            case when i % 19 <> 0 then
                timestamptz '2000-01-01 00:00:00+00' + (i % 31 - 15) * interval '1 day' end,
            i % 3, null, i % 11, case when i % 5 <> 0 then i % 23 end,
            i % 13, case when i % 17 = 0 then repeat('z', 4000) end,
            null, case when i % 3 = 1 then i end, null, i % 23 = 1, i
        from generate_series(1, 12500) as s(i)
    """)
    db.execute("update task_page set start_at = '-infinity' where id = 11999")
    db.execute("update task_page set start_at = 'infinity' where id = 12000")
    db.execute("analyze task_page")
    rows = db.execute("""
        select id, title, start_at::text, stage, priority, label
        from task_page where not hidden
    """).fetchall()
    by_id = {r[0]: r[1:] for r in rows}
    assert len(by_id) > 11000
    select = """select id,title,start_at,stage,priority,label,event_at,owner_id,
                parent_id,edited_by,edited_at,other_id,flag,hidden
                from task_page where not hidden"""
    for key, offset in [
        ("start_at asc nulls last", 0),
        ("start_at desc nulls first", 83),
        ("start_at desc nulls last", 211),
        ("start_at asc nulls first", 6),
        ("stage asc", 31),
    ]:
        order = f" order by {key}, priority desc nulls last, stage desc, id"
        expected = db.execute("select id from task_page where not hidden" + order).fetchall()
        page = select + order + f" limit 50 offset {offset}"
        for _ in range(2):
            got = db.execute(page).fetchall()
            assert [r[0] for r in got] == [i for i, in expected[offset:offset + 50]], key
            assert all(r[1:6] == by_id[r[0]] for r in got)

    # A rejected key may still be required to evaluate a throwing predicate.
    db.execute("savepoint must_raise")
    try:
        db.execute(select + " and 1/(12000-id) = 0 order by start_at, id limit 50").fetchall()
    except psycopg.errors.DivisionByZero:
        db.execute("rollback to savepoint must_raise")
    else:
        raise AssertionError("sort suppressed a filter error")
    db.execute("rollback")


if __name__ == "__main__":
    with psycopg.connect(autocommit=True, prepare_threshold=None) as db:
        check(db)
    print("heap top page checks passed")
