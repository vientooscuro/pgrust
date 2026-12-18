"""A correlated count may stop once more than n qualifying rows exist."""
import psycopg


def nodes(p):
    yield p
    for c in p.get("Plans", ()):
        yield from nodes(c)


def check(db):
    db.execute("begin")
    db.execute("create temporary table account(id int primary key, kind text)")
    db.execute("create temporary table member(sid int, owner_id int, label int)")
    db.execute("create temporary table labels(id int primary key, deleted bool)")
    db.execute("insert into account select i, case when i%5<>0 then 'a' else 'b' end from generate_series(1,2000) g(i)")
    db.execute("insert into labels select i, case when i%11<>0 then i%7=0 end from generate_series(1,101) g(i)")
    db.execute("""
        insert into member
        select case when j%4<>0 then i*100+j end, i, case when j%9<>0 then (i+j)%106 end
        from generate_series(1,2000) g(i), generate_series(1,19) x(j)
        where j <= case when i%19=0 then 19 else i%5 end
    """)
    db.execute("create index member_owner on member (owner_id)")
    db.execute("insert into member values (0,null,1)")
    for t in ("account", "member", "labels"):
        db.execute("analyze " + t)

    def query(n, expr="f.sid", op=">", table="labels", order="order by a.id", criteria="not d.deleted"):
        return f"""
            select a.id from account a
            where (select count({expr}) from (member f left join {table} d on f.label=d.id)
                   where f.owner_id=a.id and {criteria}) {op} {n} and a.kind='a'
            {order} limit 37 offset 2
        """

    def expected(n, star=False, mul=1):
        rows = []
        for i in range(1,2001):
            if not i%5:
                continue
            labels = [(i+j)%106 for j in range(1,20 if not i%19 else i%5+1) if (star or j%4) and j%9]
            if mul * sum(0 < k <= 101 and k%11 != 0 and k%7 != 0 for k in labels) > n:
                rows.append((i,))
        return rows[2:39]

    def count_scans(sql):
        plan = db.execute("explain (format json) " + sql).fetchone()[0][0]["Plan"]
        return sum(n.get("Relation Name") == "member" for n in nodes(plan))

    for n in (0, 1, 5):
        assert db.execute(query(n, order="")).fetchall() == expected(n)
    # A bitmap-fed hash below a limit cannot be reopened. Discard the
    # candidate before it owns a SubPlan or parameters in the parent.
    db.execute("set local enable_nestloop=off")
    fallback = query(5, order="").replace("select a.id from", "select a.id, (select a.id + 1) from")
    assert count_scans(fallback) == 1
    assert db.execute(fallback).fetchall() == [(i, i+1) for i, in expected(5)]
    db.execute("set local enable_nestloop=on")

    # Exercise the small dimension with the same two indexed inputs a
    # larger table would use, independently of local cost constants.
    db.execute("set local enable_seqscan=off")
    db.execute("set local enable_bitmapscan=off")
    assert count_scans(query(5, order="")) == 2
    assert count_scans(query(5)) == 1
    assert expected(11) != expected(11, star=True)
    for expr in ("f.sid", "*"):
        sql = query(11, expr=expr, order="")
        assert count_scans(sql) == 2
        assert db.execute(sql).fetchall() == expected(11, star=expr == "*")
    db.execute("create temp table aliases as select * from labels union all select * from labels")
    db.execute("analyze aliases")
    duplicate = query(5, table="aliases", order="")
    assert count_scans(duplicate) == 1
    assert db.execute(duplicate).fetchall() == expected(5,mul=2)
    assert count_scans(query(5, order="", op="<=")) == 1
    assert count_scans(query(5, order="", expr="distinct f.label")) == 1
    assert count_scans(query(5, order="", criteria="not d.deleted and random()>0")) == 1
    assert count_scans(query(5, order="", criteria="not d.deleted and 1/(f.sid-101)>0")) == 1
    assert count_scans(query(0, order="")) == 1
    assert count_scans(query(1, order="")) == 1
    db.execute("create temp table computed (id int primary key, deleted bool generated always as (1/(id-1)>0) virtual)")
    assert count_scans(query(5, table="computed", order="")) == 1
    db.execute("set local enable_indexonlyscan=off")
    assert count_scans(query(5,order="")) == 1
    db.execute("set local enable_indexonlyscan=on")

    # A generic plan may not retain the uniqueness proof across a PK drop.
    db.execute("set local plan_cache_mode=force_generic_plan")
    db.execute("prepare enough as " + query(5,order=""))
    assert db.execute("execute enough").fetchall() == expected(5)
    for deferred in (False, True):
        db.execute("savepoint replace_pk")
        db.execute("alter table labels drop constraint labels_pkey")
        if deferred:
            db.execute("alter table labels add primary key (id) deferrable initially deferred")
        db.execute("insert into labels select * from labels")
        assert db.execute("execute enough").fetchall() == expected(5,mul=2)
        assert count_scans(query(5,order="")) == 1
        db.execute("rollback to savepoint replace_pk")
    db.execute("rollback")


if __name__ == "__main__":
    with psycopg.connect(autocommit=True) as db:
        check(db)
