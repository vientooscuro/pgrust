"""An index-only upper bound can rule out a filtered count, never certify it."""
import psycopg
import sys

def nodes(plan):
    yield plan
    for child in plan.get("Plans", ()):
        yield from nodes(child)

def check(db, baseline=False):
    db.execute("set local statement_timeout='4s'")
    db.execute("create temporary table subjects(id int primary key, flag bool, moment timestamptz default '2004-04-04 04:30+00')")
    db.execute("insert into subjects(id, flag) select i, i%17<>0 from generate_series(1,4000) i")
    db.execute("create temporary table events(subject int, kind text, hidden bool, payload int)")
    db.execute("""insert into events
        select i, case when j%5<>0 then 'a' end, case when j%7<>0 then j%6=0 end,
               case when j%3<>0 then i end
        from generate_series(1,1000) i cross join lateral generate_series(1, i%13) j""")
    db.execute("insert into events values (null,'a',false,8),(1,'a',false,null),(1,'a',false,null),(2,'a',null,2)")
    db.execute("create temporary table keys_list(k int primary key)")
    db.execute("insert into keys_list values (1),(2)")
    for name in ("subjects","events","keys_list"):db.execute("analyze "+name)
    def select(n=2, arg="*", extra="", limit=50, joined=False, hi=200, condition="true"):
        join=" left join keys_list d on d.k=p.id" if joined else ""
        return f"""select p.id from subjects p{join}
        where p.id between 1 and {hi} and p.flag and {condition}
        and (select count({arg}) from events e where e.subject=p.id
        and e.kind='a' and not e.hidden {extra}) > {n}
        order by p.id limit {limit}"""
    def expected(n,star=True,limit=50):
        rows=[]
        for i in range(1,1001):
            total=sum(1 for j in range(1,i%13+1) if j%5 and j%7 and j%6 and (star or j%3))
            if i==1 and star:total+=2
            if i%17 and total>n:rows.append((i,))
        return rows[:limit]
    def paired(q):
        root=db.execute("explain (format json) "+q).fetchone()[0][0]["Plan"]
        probes=[n["Node Type"] for n in nodes(root) if n.get("Relation Name")=="events"]
        return sorted(probes)==["Index Only Scan","Index Scan"]
    assert not paired(select())
    db.execute("create index event_subject on events(subject)")
    for n in (0,1,2,3,256,257):
        assert db.execute(select(n)).fetchall()==expected(n)
    assert db.execute(select(2,arg="e.payload")).fetchall()==expected(2,False)
    assert db.execute(select(2,limit=0)).fetchall()==[]
    assert db.execute(select(2,limit=4000,hi=1100)).fetchall()==expected(2,limit=4000)
    assert db.execute(select(2,joined=True)).fetchall()==expected(2)
    assert not paired(select(0))
    assert not paired(select(257))
    assert not paired(select(extra="and random() >= 0"))
    assert not paired(select(extra="and 5/(e.payload-1)>0"))
    assert not paired(select(arg="distinct e.subject"))
    assert not paired(select(arg="1/(e.payload-1)"))
    db.execute("alter table events enable row level security")
    assert not paired(select())
    db.execute("alter table events disable row level security")
    db.execute("set local enable_indexonlyscan=off")
    assert not paired(select())
    db.execute("set local enable_indexonlyscan=on")
    if not baseline:
        # The wide interval is cheaper as a streamed grouping. A
        # short interval fits two index probes per qualifying parent.
        assert not paired(select(hi=1100))
        assert paired(select()), "filtered count did not use a covering upper bound"
        assert paired(select(joined=True))

    def dated(value):
        return select(condition=f"p.moment > ('{value}'::text)::date")

    db.execute("set local timezone='UTC'")
    db.execute("prepare date_window as " + dated("2004-04-04"))
    if not baseline:
        assert paired("execute date_window")
    for zone, visible in (("UTC", True), ("America/New_York", False), ("UTC", True)):
        db.execute(f"set local timezone='{zone}'")
        assert db.execute("execute date_window").fetchall() == (expected(2) if visible else [])
    db.execute("deallocate date_window")
    db.execute("savepoint invalid_day")
    try:
        db.execute(dated("2001-02-29")).fetchall()
    except psycopg.Error as err:
        assert err.sqlstate == "22008", err.sqlstate
        db.execute("rollback to savepoint invalid_day")
    else:
        raise AssertionError("invalid date accepted")


with psycopg.connect(autocommit=True,prepare_threshold=None) as db:
    db.execute("begin")
    try:check(db,"oracle" in sys.argv)
    finally:db.execute("rollback")
print("filtered count controls passed")
