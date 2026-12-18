"""Targeted SQL checks. Run with psycopg 3 and PG* pointing at a disposable database."""

import psycopg


def check(db):
    db.execute("begin read write")
    db.execute("create temporary table parent_page (id int primary key, active bool, note varchar(17))")
    db.execute("create temporary table lookup_page (id int primary key, v int)")
    db.execute("insert into parent_page select i, i % 2 = 0, 'note' from generate_series(1, 40) g(i)")
    db.execute("insert into lookup_page values (1, 10), (2, 20), (3, 30), (4, 40), (5, 40)")
    db.execute("create temporary sequence page_calls")

    def rows(query):
        return db.execute(query, prepare=False).fetchall()

    def fails(query, sqlstate):
        db.execute("savepoint expected_error")
        try:
            rows(query)
        except psycopg.Error as exc:
            assert exc.sqlstate == sqlstate, (query, exc.sqlstate, exc)
        else:
            raise AssertionError(query)
        finally:
            db.execute("rollback to expected_error")
            db.execute("release expected_error")

    # Describing a page must leave expressions untouched and preserve typmods.
    cur = db.execute("""
        select note as label, 1::numeric(7,2) as cost, active, nextval('page_calls')
        from parent_page limit 0
    """)
    assert cur.fetchall() == []
    assert [(d.name, d.type_code) for d in cur.description] == [
        ("label", 1043), ("cost", 1700), ("active", 16), ("nextval", 20)
    ]
    assert [cur.pgresult.fmod(i) for i in range(2)] == [21, (7 << 16) + 6]
    assert rows("select nextval('page_calls')") == [(1,)]
    fails("select id from parent_page limit 0 offset -1", "2201X")
    fails("select id from parent_page limit 0 offset (select 1 / (id - 1) from parent_page where id = 1)", "22012")
    assert rows("""
        with written as (insert into lookup_page values (6, 60) returning id)
        select id from written limit 0
    """) == []
    assert rows("select v from lookup_page where id = 6") == [(60,)]

    db.execute("set local plan_cache_mode = force_generic_plan")
    q = "select id, active from parent_page order by id desc limit %s"
    for count in (0, 2, 0):
        assert db.execute(q, (count,), prepare=True).fetchall() == [(40, True), (39, False)][:count]
    lookup = "(select v from lookup_page where id = %s)"
    q = f"select {lookup}, {lookup}"
    for pair in [(1, 2), (2, 1)]:
        assert db.execute(q, pair, prepare=True).fetchone() == tuple(i * 10 for i in pair)
    db.execute("set local plan_cache_mode = auto")

    # More siblings than nested execution lanes. Repeated immutable lookups
    # can share their scalar result. Different binds and volatile calls cannot.
    cols = ", ".join(f"(select v from lookup_page where id = {1 + i % 2})" for i in range(80))
    assert rows("select " + cols) == [tuple([10, 20] * 40)]
    assert rows("""
        select (select nextval('page_calls') from lookup_page where id = 1),
               (select nextval('page_calls') from lookup_page where id = 1)
    """) == [(2, 3)]
    assert rows("""
        select p.id, (select v from lookup_page where id = p.id),
               (select v from lookup_page where id = p.id + 1)
        from parent_page p where id in (1,2) order by id
    """) == [(1, 10, 20), (2, 20, 30)]
    fails("select (select v from lookup_page where v = 40)", "21000")

    # A CTE referenced only by another unused CTE has no external reader.
    chain = """
        with recursive steps(i) as (
            select 1 union all select i + 1 from steps where i < 3
        ), unused as materialized (select i, nextval('page_calls') from steps)
    """
    assert rows(chain + "select 42") == [(42,)]
    assert rows("select nextval('page_calls')") == [(4,)]
    assert rows(chain + "select i from unused order by i limit 2") == [(1,), (2,)]
    assert rows(chain + "select (select sum(i) from steps)") == [(6,)]

    # The input bound is a prefix only. Fanout and a residual filter
    # require the outer limit and must preserve null-extended rows.
    ordered = "select id, active, note from parent_page order by id + 0"
    assert rows(f"""
        select p.id, p.active, l.v from ({ordered}) p
        left join lookup_page l on l.v = p.id * 10 limit 4 offset 3
    """) == [(4, True, 40), (4, True, 40), (5, False, None), (6, True, 60)]
    assert rows(f"""
        select p.id from ({ordered}) p left join lookup_page l on p.id = l.id
        where l.v is null limit 2 offset 1
    """) == [(8,), (9,)]
    ties = rows("select id from lookup_page order by v fetch first 4 rows with ties")
    assert ties[:3] == [(1,), (2,), (3,)] and sorted(ties[3:]) == [(4,), (5,)]
    assert rows("""
        (select id from parent_page where id < 3 order by id)
        union all (select id from parent_page order by id desc) limit 4 offset 1
    """) == [(2,), (40,), (39,), (38,)]
    # A top-level positive limit must not force a partial recursive
    # reader to completion, or truncate a reader below a blocking sort.
    assert rows("""
        with recursive nums(i) as (
            select 1 union all select i + 1 from nums where i < 200
        ) select i from nums limit 3
    """) == [(1,), (2,), (3,)]
    assert rows("""
        with recursive nums(i) as (
            select 1 union all select i + 1 from nums where i < 5
        ), report as materialized (
            select i from nums union all select i + 5 from nums order by 1 desc
        ) select r.i, t.n from report r left join (select count(*) n from report) t
          on true limit 3
    """) == [(10, 10), (9, 10), (8, 10)]

    # The last join can invalidate a cardinality proof based on a
    # prefix. A failed shortcut must retain both matches of the last key.
    db.execute("analyze parent_page")
    db.execute("analyze lookup_page")
    spine = """
        select p.id, a.v, b.v, c.v, d.id from parent_page p
        left join lookup_page a on a.id = p.id
        left join lookup_page b on b.id = p.id + 1
        left join lookup_page c on c.id = p.id + 2
        left join lookup_page d on
    """
    assert rows(spine + " d.id = p.id + 3 order by p.id limit 2") == [
        (1, 10, 20, 30, 4), (2, 20, 30, 40, 5)
    ]
    assert rows(spine + " d.v = p.id * 10 order by p.id, d.id limit 2 offset 3") == [
        (4, 40, 40, 60, 4), (4, 40, 40, 60, 5)
    ]
    page = rows("""
        select p.id, l.id from parent_page p left join lookup_page l
          on l.id = (select count(*) from lookup_page c where c.id <= p.id)
        limit 3
    """)
    assert len(page) == 3 and all(right == min(left, 6) for left, right in page)

    # An uncorrelated aggregate on the inner side must wait for an
    # outer row, then produce its single result for every rescan.
    folded = """
        with src as materialized (select id from lookup_page where id = {}),
             totals as (select sum(1 / (id - 1)) as n from lookup_page)
        select s.id, t.n from src s, totals t
    """
    assert rows(folded.format(99)) == []
    fails(folded.format(1), "22012")
    assert rows("""
        with src as materialized (select id from lookup_page where id < 4),
             totals as (select count(*) as n from parent_page where id >= (select min(id) from src))
        select s.id, t.n from src s, totals t order by s.id
    """) == [(1, 40), (2, 40), (3, 40)]

    # Never run a guarded SQL function for an untaken arm. A cached
    # numeric or null belongs only to its input row and source column.
    db.execute("""
        create function pg_temp.page_total(i integer) returns numeric
        language sql stable set search_path = pg_temp as $$
            select case when i = 3 then null else (12 / (i - 1))::numeric end
        $$
    """)
    assert rows("""
        select p.id,
            case when p.id = 2 then pg_temp.page_total(p.id) + 1 end,
            case when p.id > 1 then pg_temp.page_total(p.id) end,
            case when p.id > 1 then pg_temp.page_total(p.id) end,
            pg_temp.page_total(l.id)
        from parent_page p left join lookup_page l on l.id = p.id + 1
        where p.id <= 4 order by p.id
    """) == [
        (1, None, None, None, 12), (2, 13, 12, 12, None),
        (3, None, None, None, 4), (4, None, 4, 4, 3)
    ]
    fails("""
        select case when id > 1 then pg_temp.page_total(id) end, pg_temp.page_total(id)
        from parent_page where id = 1
    """, "22012")
    db.execute("""
        create function pg_temp.page_tick(i integer) returns bigint
        language sql volatile set search_path = pg_temp as $$ select nextval('page_calls') $$
    """)
    assert rows("""
        select pg_temp.page_tick(id) + 1 = pg_temp.page_tick(id)
        from parent_page where id = 1
    """) == [(True,)]

    # An expression-key merge join needs an alternative on this engine.
    # A replan cannot change the session settings or execute a row twice.
    db.execute("create temporary table src_alt (id integer)")
    db.execute("create temporary table dim_alt (id integer)")
    db.execute("insert into src_alt select i from generate_series(1, 256) g(i)")
    db.execute("insert into dim_alt select i from generate_series(1, 128) g(i)")
    db.execute("analyze src_alt")
    db.execute("analyze dim_alt")
    db.execute("create temporary sequence visits")
    db.execute("set local enable_hashjoin = off")
    db.execute("set local enable_mergejoin = on")
    db.execute("set local plan_cache_mode = force_generic_plan")
    tail = " from src_alt a join dim_alt b on a.id + 1 = b.id + 0 order by a.id"
    assert rows("select a.id, b.id" + tail) == [(i, i + 1) for i in range(1, 128)]
    q = "select a.id, b.id, nextval('visits')" + tail + " limit %s"
    for count, base in ((2, 0), (4, 2)):
        assert db.execute(q, (count,), prepare=True).fetchall() == [
            (i, i + 1, base + i) for i in range(1, count + 1)
        ]
        assert rows("show enable_hashjoin") == [("off",)]
        assert rows("show enable_mergejoin") == [("on",)]
    fails("select 10 / (a.id - 1), b.id" + tail, "22012")

    # Keep executor-start permissions even if there will be no reads.
    if rows("show is_superuser") == [("off",)]:
        db.execute("""
            create function pg_temp.denied() returns integer language sql volatile
            set search_path = pg_temp as $$ select 7 $$
        """)
        db.execute("revoke all on function pg_temp.denied() from public, current_user")
        db.execute("revoke all on table parent_page from public, current_user")
        for expr in ("pg_temp.denied()", "id from parent_page"):
            fails("select " + expr + " limit 0", "42501")
            fails(f"""
                with t as materialized (select {expr}),
                     u as materialized (select * from t)
                select 1
            """, "42501")
    db.execute("rollback")


if __name__ == "__main__":
    with psycopg.connect(autocommit=True) as db:
        check(db)
