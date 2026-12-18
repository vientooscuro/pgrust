"""Exercise real key changes after a streak of cached seeks and nulls."""
import psycopg


def kinds(n):
    yield n["Node Type"]
    for p in n.get("Plans", []):
        yield from kinds(p)


def check(db):
    db.execute("begin")
    try:
        for name in ("enable_hashjoin", "enable_mergejoin", "enable_memoize"):
            db.execute(f"set local {name}=off")
        db.execute("set local max_parallel_workers_per_gather = 0")
        db.execute("set local plan_cache_mode = force_generic_plan")
        db.execute("create temporary table pending_inner(k int primary key, v int)")
        db.execute("insert into pending_inner select i, i*100 from generate_series(0,4095) i")
        db.execute("insert into pending_inner values (-2147483648, -1), (2147483647, 1)")
        db.execute("analyze pending_inner")
        # Warm unique keys, then mix adjacent reuse, sample hits, skipped
        # nulls, genuine misses, fresh keys and resumed reuse in one bind.
        tail = [1,1,1,None,17,16,2,2,None,-1,-1,17,18,18,18,-2147483648,
                -2147483648,None,None,2147483647,18,4,7,None,3999,3999,4096,1]
        keys = list(range(32))*16 + tail
        db.execute("create temporary table pending_outer(i int, k int)")
        db.execute("insert into pending_outer select i,i%32 from generate_series(0,511) i")
        with db.cursor() as cur:
            cur.executemany("insert into pending_outer values (%s, %s)", enumerate(tail, start=512))
        db.execute("analyze pending_outer")
        q = "select o.i, t.v from pending_outer o left join pending_inner t on o.k=t.k"
        plan = db.execute("explain (format json) " + q).fetchone()[0][0]["Plan"]
        shape = list(kinds(plan))
        assert "Index Scan" in shape and "Nested Loop" in shape and "Memoize" not in shape, shape

        def verify():
            vals = dict(db.execute("select k,v from pending_inner"))
            expected = [(i, vals.get(k)) for i,k in enumerate(keys)]
            assert sorted(db.execute(q, prepare=True).fetchall()) == expected
            return expected
        before = verify()
        db.execute("savepoint changed")
        db.execute("delete from pending_inner where k=2")
        db.execute("update pending_inner set v=0 where k=17")
        db.execute("insert into pending_inner values(-1,99)")
        assert verify() != before
        db.execute("rollback to changed")
        assert verify() == before
    finally:
        db.execute("rollback")


if __name__ == "__main__":
    with psycopg.connect(autocommit=True) as db:
        check(db)
    print("ok")
