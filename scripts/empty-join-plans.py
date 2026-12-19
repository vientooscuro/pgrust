"""Compare folded top-level filters with ordinary join and aggregate semantics."""

from hashlib import sha256
import json
import psycopg


def denied(c, query, code):
    c.execute("savepoint expected_error")
    try:
        c.execute(query, prepare=False).fetchall()
    except psycopg.Error as e:
        assert e.sqlstate == code, (code, e.sqlstate)
    else:
        raise AssertionError(("missing sqlstate", code))
    finally:
        c.execute("rollback to savepoint expected_error")
        c.execute("release savepoint expected_error")


def check(c):
    c.execute("set local statement_timeout = '6s'")
    c.execute("create temporary table empty_parent(i int primary key, fk int)")
    c.execute("create temporary table empty_child(i int primary key, j text, fk int)")
    c.execute("create temporary table empty_dimension(i int primary key, v int)")
    c.execute("insert into empty_parent values (1,10),(2,20),(3,null)")
    c.execute("insert into empty_child values (10,'X',7),(20,'Y',8)")
    c.execute("insert into empty_dimension values (7,11),(8,21)")
    c.execute("create temporary sequence empty_sequence start 15")

    src = " from empty_parent a left join empty_child b on a.fk=b.i"
    chain = src + " left join empty_dimension c on c.i=b.fk"
    out = "select a.i as k,b.j as label,c.v as z" + chain
    expected = [(1, "X", 11), (2, "Y", 21), (3, None, None)]
    c.execute("set local plan_cache_mode=force_custom_plan")
    digest = sha256()
    plans = [
        "select a.i,b.j" + src + " where false limit 4",
        out + " where null::boolean order by a.i desc limit 9",
        out + " where a.i=null::int limit 3",
        "select a.i,b.j from empty_parent a join empty_child b on b.i=a.fk where false",
    ]
    for stmt in plans:
        row = c.execute("explain (format json, costs on) " + stmt, prepare=False).fetchone()
        plan = row[0][0]["Plan"]
        digest.update(json.dumps(plan, sort_keys=True).encode())
        assert c.execute(stmt, prepare=False).fetchall() == []
    print("plan-sha256", digest.hexdigest())
    # Warm the same prepared statement with alternating false, null and live values.
    q = out + " where %s::bool order by a.i limit %s::bigint"
    for mode in ("force_custom_plan", "force_generic_plan"):
        c.execute("set local plan_cache_mode=" + mode)
        for binary in (False, True):
            for flag, limit in [(False, 4), (True, 1), (None, 4), (True, 0), (True, 4)]:
                cur = c.execute(q, (flag, limit), binary=binary, prepare=True)
                assert [(x.name, x.type_code) for x in cur.description] == [
                    ("k", 23),
                    ("label", 25),
                    ("z", 23),
                ]
                assert cur.fetchall() == (expected[:limit] if flag else [])
                assert cur.rowcount == (len(expected[:limit]) if flag else 0)
    c.execute("set local plan_cache_mode=force_custom_plan")
    by_key = out + " where a.i=%s::int limit 1"
    for k in (None, 1, None, 2, 3, None):
        assert c.execute(by_key, (k,), prepare=True).fetchall() == ([] if k is None else [expected[k - 1]])
    # Force replanning after DDL. The live branch must still read the updated column.
    c.execute("alter table empty_child add column more int")
    c.execute("update empty_child set j=lower(j) where i=20")
    assert c.execute(by_key, (None,), prepare=True).fetchall() == []
    assert c.execute(by_key, (2,), prepare=True).fetchall() == [(2, "y", 21)]
    assert c.execute(
        "select a.i,b.j from empty_parent a left join empty_child b on false order by a.i"
    ).fetchall() == [(1, None), (2, None), (3, None)]
    assert c.execute(
        "select a.i,b.j from empty_parent a left join empty_child b on a.fk=b.i and null::bool order by a.i"
    ).fetchall() == [(1, None), (2, None), (3, None)]
    assert c.execute("select count(*)" + chain + " where false").fetchall() == [(0,)]
    assert c.execute(
        "select a.i,(select count(*) from empty_dimension c where false)" + src + " order by a.i"
    ).fetchall() == [(1, 0), (2, 0), (3, 0)]
    assert (
        c.execute("select nextval('pg_temp.empty_sequence'),1/(a.i-1)" + chain + " where false").fetchall()
        == []
    )
    assert c.execute("select nextval('pg_temp.empty_sequence')").fetchone() == (15,)
    assert (
        c.execute(
            "with changed as (update empty_dimension set v=12 where i=7 returning i) " + out + " where false"
        ).fetchall()
        == []
    )
    assert c.execute(by_key, (1,), prepare=True).fetchall() == [(1, "X", 12)]
    denied(c, "select 1/0" + chain + " where false", "22012")
    denied(c, out + " where false limit -1", "2201W")
    denied(c, out + " where false offset -1", "2201X")
    # No role changes. Check denied SELECT if this isolation role cannot bypass ACL.
    c.execute("savepoint rightempty_sequence")
    c.execute("revoke select on table empty_child from current_user")
    acl = not c.execute("select has_table_privilege('pg_temp.empty_child','select')").fetchone()[0]
    if acl:
        denied(c, out + " where false", "42501")
    c.execute("rollback to savepoint rightempty_sequence")
    c.execute("release savepoint rightempty_sequence")
    c.execute("alter table empty_child enable row level security")
    c.execute("alter table empty_child force row level security")
    rls = c.execute("select row_security_active('pg_temp.empty_child')").fetchone()[0]
    assert c.execute(by_key, (None,), prepare=True).fetchall() == []
    assert c.execute(by_key, (2,), prepare=True).fetchall() == ([(2, None, None)] if rls else [(2, "y", 21)])
    if rls:
        c.execute("set local row_security=off")
        denied(c, out + " where false", "42501")
    print(
        "folded joins, descriptors, DDL, custom/generic, errors, effects ok. acl", int(acl), "rls", int(rls)
    )


if __name__ == "__main__":
    with psycopg.connect(autocommit=True, prepare_threshold=None) as db:
        db.execute("begin")
        try:
            check(db)
        finally:
            db.execute("rollback")
