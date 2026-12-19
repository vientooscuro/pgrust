"""Isolated PG and PGRust comparison, no persistent objects or timing."""

import psycopg


def all_nodes(plan):
    yield plan
    for child in plan.get("Plans", ()):
        yield from all_nodes(child)


def check(c):
    c.execute("begin isolation level serializable")
    try:
        for guc in (
            "statement_timeout='6s'",
            "enable_nestloop=off",
            "enable_mergejoin=off",
            "enable_hashjoin=on",
            "max_parallel_workers_per_gather=0",
        ):
            c.execute("set local " + guc)
        c.execute("create temporary table probe_outer(id int primary key, k int)")
        c.execute("create temporary table probe_fact(parent int, k int)")
        c.execute("create temporary table probe_build(k int, v int)")
        c.execute("insert into probe_outer values(1,9),(2,null),(3,1),(4,2),(5,1),(6,9)")
        c.execute(
            "insert into probe_fact select 1 + i%2, case when i%23<>0 then i%1500 end from generate_series(1,12000) s(i)"
        )
        c.execute("insert into probe_build select i, i%79 from generate_series(1,1200) s(i)")
        c.execute("insert into probe_build values (2,700),(null,900),(3,null)")
        for t in ("probe_outer", "probe_fact", "probe_build"):
            c.execute("analyze " + t)
        # A missing key (also a NULL probe) contributes one null-extended row.
        values = {i: [i % 79] for i in range(1, 1201)}
        values[2].append(700)
        values[3].append(-1)
        expected = {1: 0, 2: 0}
        for i in range(1, 12001):
            key = i % 1500 if i % 23 else None
            expected[1 + i % 2] += sum(values.get(key, [-1]))
        query = """select x.id, (select sum(coalesce(b.v,-1))
                   from probe_fact f left join probe_build b on b.k=f.k
                   where f.parent=x.k) as total
                 from probe_outer x where x.id>=%s::int order by x.id limit 6"""
        for mode in ("force_custom_plan", "force_generic_plan"):
            c.execute("set local plan_cache_mode=" + mode)
            c.execute("set local work_mem=" + ("'4MB'" if mode == "force_custom_plan" else "'64kB'"))
            e = c.execute(
                "explain (analyze, timing off, summary off, buffers, format json) " + query, (99,), prepare=False
            ).fetchone()[0][0]["Plan"]
            left = sum(int(n["Node Type"] == "Hash Join" and n.get("Join Type") == "Left") for n in all_nodes(e))
            print(
                mode,
                "hash_left",
                left,
                "empty_pages",
                e.get("Shared Hit Blocks", 0) + e.get("Local Hit Blocks", 0) + e.get("Local Read Blocks", 0),
            )
            assert left >= 1, "expected a correlated left hash join"
            for low in (99, 1, 6, 3, None, 1):
                rows = [(1, None), (2, None), (3, expected[1]), (4, expected[2]), (5, expected[1]), (6, None)]
                want = [r for r in rows if low is not None and r[0] >= low]
                assert c.execute(query, (low,), prepare=True).fetchall() == want
            c.execute("savepoint build_change")
            c.execute("delete from probe_build")
            assert c.execute(query, (3,), prepare=True).fetchall() == [(3, -6000), (4, -6000), (5, -6000), (6, None)]
            c.execute("rollback to savepoint build_change")
            c.execute("release savepoint build_change")
            assert c.execute(query, (5,), prepare=True).fetchall() == [(5, expected[1]), (6, None)]
        c.execute("create temporary sequence probe_counter start 17")
        effects = query.replace(
            "sum(coalesce(b.v,-1))", "count(nextval('pg_temp.probe_counter')) + sum(coalesce(b.v,-1))"
        )
        assert c.execute(effects, (6,), prepare=False).fetchall() == [(6, None)]
        assert c.execute("select nextval('pg_temp.probe_counter')").fetchone() == (17,)
        n = sum(1 + (i % 23 != 0 and i % 1500 in (2, 3)) for i in range(2, 12001, 2))
        assert c.execute(effects, (5,), prepare=False).fetchall() == [(5, n + expected[1]), (6, None)]
        assert c.execute("select nextval('pg_temp.probe_counter')").fetchone() == (18 + n,)
        bad = query.replace("sum(coalesce(b.v,-1))", "sum(coalesce(b.v,-1)/(f.parent-f.parent))")
        assert c.execute(bad, (6,), prepare=True).fetchall() == [(6, None)]
        c.execute("savepoint on_error")
        try:
            c.execute(bad, (5,), prepare=True).fetchall()
        except psycopg.Error as e:
            assert e.sqlstate == "22012", e.sqlstate
            c.execute("rollback to savepoint on_error")
        else:
            raise AssertionError("missing reachable division by zero")
        assert c.execute(query, (5,), prepare=True).fetchall() == [(5, expected[1]), (6, None)]
        print("empty outer, delayed first match, duplicates, NULL, fresh binds, rewrites, errors and effects passed")
    finally:
        c.execute("rollback")


with psycopg.connect(autocommit=True, prepare_threshold=None) as c:
    check(c)
