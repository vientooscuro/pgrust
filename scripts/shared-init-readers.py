"""Exercise independent materialized readers and the full-width rejection control."""

import psycopg

keys = (4, 7, 0, 12, 3, 10, 9, 5, 13, 6, 8, 2, 1, 17, 4, 10, 2, 0)
readers = ",".join(f"(select sum(t) from cells where k={k})" for k in keys)
producer = """select k,sum(v) as t from form_small where v<=%s::int group by k"""
cold = f"with cells as materialized ({producer}) select {readers}"
wide = f"with cells as materialized (select k,v as t from form_big) select {readers}"


def totals(n):
    return tuple(sum(i for i in range(1, n + 1) if i % 9 and i % 13 == k) or None for k in keys)


def check(db):
    db.execute("begin")
    try:
        db.execute("set local statement_timeout = '5s'")
        db.execute("set local plan_cache_mode = force_generic_plan")
        for name, n in (("small", 383), ("big", 4096)):
            db.execute(f"create temporary table form_{name}(k int,v int)")
            db.execute(f"""insert into form_{name}
                select i%13 as k, case when i%9<>0 then i end as v
                from generate_series(1,{n}) i""")
            db.execute(f"analyze form_{name}")
        for i, b in enumerate((383, 0, None, 31, 1, 383)):
            rows = db.execute(cold, (b,), prepare=True, binary=bool(i % 2)).fetchall()
            assert rows == [totals(b or 0)], i
        assert db.execute(wide).fetchall() == [totals(4096)]
        # Each guarded reader may throw, but only when actually requested.
        requests = ",".join(f"case when %s::bool then (select sum(v/(k-{k})) from cells) end" for k in range(4))
        guarded = f"with cells as materialized (select k,v from form_small) select {requests}"
        skip = (False,) * 4
        assert db.execute(guarded, skip, prepare=True).fetchall() == [(None,) * 4]
        db.execute("savepoint form_bad")
        try:
            db.execute(guarded, (False, False, True, False), prepare=True).fetchall()
        except psycopg.Error as e:
            assert e.sqlstate == "22012", e.sqlstate
        else:
            raise AssertionError("missing division by zero")
        finally:
            db.execute("rollback to savepoint form_bad")
        assert db.execute(guarded, skip, prepare=True).fetchall() == [(None,) * 4]
        db.execute("create temporary sequence form_ticket")
        # Count producer visits independently of reader count.
        observable = f"""with cells as materialized (
                        select k,nextval('form_ticket') as t from form_small)
                        select {readers}"""
        db.execute(observable).fetchall()
        assert db.execute("select currval('form_ticket')").fetchone() == (383,)
    finally:
        db.execute("rollback")


with psycopg.connect(autocommit=True, prepare_threshold=None) as db:
    check(db)
print("checked shared readers, rebind, wide input, skipped and demanded errors, producer visits")
