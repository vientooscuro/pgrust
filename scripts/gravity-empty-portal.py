"""Run only on an isolated copy. Roll back every temporary object and SET."""
import psycopg

def denied(c, query, code, args=()):
    c.execute("savepoint page_guard")
    try:
        c.execute(query, args, prepare=False).fetchall()
    except psycopg.Error as error:
        assert error.sqlstate == code, (error.sqlstate, code)
    else:
        raise AssertionError(("expected error", code))
    finally:
        c.execute("rollback to savepoint page_guard")
        c.execute("release savepoint page_guard")

def check(c):
    c.execute("begin")
    try:
        c.execute("set local statement_timeout='5s'")
        c.execute("create temporary table page_none (i int primary key, label text)")
        c.execute("insert into page_none values (0, 'a'), (1, 'b')")
        c.execute("create temporary sequence page_cnt start 13")
        c.execute("set local plan_cache_mode=force_custom_plan")
        row = "select i as key_i, label, nextval('pg_temp.page_cnt') as x, 1/i as z from page_none"
        for order in ("", " order by i desc", " order by label collate \"C\""):
            for binary in (False, True):
                cur = c.execute(row + " where false" + order + " limit 5", (), prepare=False, binary=binary)
                assert [(d.name, d.type_code) for d in cur.description] == [('key_i', 23), ('label', 25), ('x', 20), ('z', 23)]
                assert cur.fetchall() == [] and cur.rowcount == 0 and cur.statusmessage == "SELECT 0"
        assert c.execute("select nextval('pg_temp.page_cnt')").fetchone() == (13,)
        q = "select i, label from page_none where %s::bool order by i limit %s::bigint"
        for mode in ("force_custom_plan", "force_generic_plan"):
            c.execute("set local plan_cache_mode=" + mode)
            for on, n in ((False, 5), (True, 5), (None, 1), (True, 1), (False, 1), (True, 0), (True, 2)):
                want = [(0, 'a'), (1, 'b')][:n] if on else []
                assert c.execute(q, (on,n), prepare=True).fetchall() == want
        c.execute("set local plan_cache_mode=force_custom_plan")
        for order in ("", " order by i"):
            base = "select i from page_none where false" + order
            denied(c, base + " limit %s::bigint", "2201W", (-1,))
            denied(c, base + " limit 3 offset %s::bigint", "2201X", (-1,))
        assert c.execute("select count(*) from page_none where false limit 1").fetchall() == [(0,)]
        assert c.execute("(select i from page_none where false) union all (select i from page_none where i=1) limit 1").fetchall() == [(1,)]
        c.execute("declare page_cursor no scroll cursor for select i from page_none where false limit 3")
        assert c.execute("fetch forward 1 from page_cursor").fetchall() == []
        assert c.execute("fetch all from page_cursor").fetchall() == []
        c.execute("close page_cursor")
        print("portal metadata, binary, volatile, rebinding, bounds and branches passed")
    finally:
        c.execute("rollback")

with psycopg.connect(autocommit=True, prepare_threshold=None) as conn:
    check(conn)
