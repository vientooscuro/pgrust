"""Project NULL across an unread variable-width gap in a heap index walk."""
import psycopg


def check(db, bitmap):
    db.execute("begin")
    db.execute("set local statement_timeout='4s'")
    db.execute("set local plan_cache_mode=force_generic_plan")
    db.execute("set local enable_seqscan=off")
    if bitmap:
        db.execute("set local enable_indexscan=off")
        db.execute("set local enable_indexonlyscan=off")
    else:
        db.execute("set local enable_bitmapscan=off")
    columns=", ".join(f"a{i} text" for i in range(24))
    db.execute(f"create temporary table late_test(id int, k int, legacy text, {columns})")
    db.execute("insert into late_test(id,k,legacy) values(0,0,'old')")
    db.execute("alter table late_test drop column legacy")
    db.execute("alter table late_test add column flag boolean default true")
    db.execute("alter table late_test add column token text")
    db.execute("alter table late_test alter column token set storage external")
    db.execute("""
        insert into late_test (id,k,a0,a10,a23,flag,token)
        select n,n%11,repeat('a',n%132),case when n%7=0 then 'x' end,'z',
               case when n%17=0 then n%4=0 end,
               case when n%113=0 then repeat('x',10001) end
        from generate_series(1,2048) g(n)
    """)
    db.execute("create index late_key on late_test(k)")
    db.execute("analyze late_test")
    db.execute("""
        prepare pick(int) as
        select id,flag from late_test where k=$1 and (flag is null or not flag) order by id
    """)
    db.execute("""
        prepare required(int) as
        select count(*),sum(id) from late_test where k=$1 and flag is not null
    """)
    db.execute("""
        prepare toast(int) as
        select id,token from late_test where k=$1 and token is not null order by id
    """)
    for k in (0,3,11,"null",0):
        ids = [i for i in range(2049) if i%11==k]
        assert db.execute(f"execute pick({k})").fetchall() == [
            (i,None if i%17 else False) for i in ids if i%17 or i%4
        ]
        present = [i for i in ids if i%17==0]
        assert db.execute(f"execute required({k})").fetchone() == (len(present),sum(present) if present else None)
        assert db.execute(f"execute toast({k})").fetchall() == [(i,"x"*10001) for i in ids if i and i%113==0]
    for stmt in ("pick","required","toast"):
        db.execute(f"deallocate {stmt}")
    # Ensure early and mandatory filters account for each row exactly once.
    for predicate,expected in (("flag is null or not flag",len([i for i in ids if i%17 or i%4])),
                               ("flag is not null",len(present))):
        sql=f"select count(*),sum(id) from late_test where k=0 and ({predicate})"
        result=db.execute("explain (analyze,format json,timing off) "+sql).fetchone()[0][0]["Plan"]
        kind="Bitmap Heap Scan" if bitmap else "Index Scan"
        scan=next(x for x in result["Plans"] if x["Node Type"]==kind)
        assert scan["Actual Rows"]==expected
        assert scan["Rows Removed by Filter"]==len(ids)-expected
    db.execute("create temporary sequence visits")
    sql="select count(*) from late_test where k=0 and case when nextval('visits')>0 then flag is not null end"
    assert db.execute(sql).fetchone()==(len(present),)
    assert db.execute("select last_value from visits").fetchone()==(len(ids),)
    db.execute("savepoint raises")
    try:
        db.execute("select count(*) from late_test where k=0 and case when flag is null then 1/(id-id)=1 else true end")
    except psycopg.Error as exc:
        assert exc.sqlstate=="22012"
    else:
        raise AssertionError("required filter error lost")
    db.execute("rollback to raises")
    if bitmap:
        # Interleave keys on each page so a lossy page has to reject rows.
        db.execute("set local work_mem='64kB'")
        db.execute("""
            insert into late_test(id,k,a0,flag)
            select n,80+n%3,repeat('z',1530),case when n%19=0 then true end
            from generate_series(3001,9200) g(n)
        """)
        db.execute("analyze late_test")
        query="select count(*),sum(id) from late_test where k=80 and flag is null"
        result=db.execute("explain (analyze,format json,timing off) "+query).fetchone()[0][0]["Plan"]
        scan=next(x for x in result["Plans"] if x["Node Type"]=="Bitmap Heap Scan")
        assert scan.get("Lossy Heap Blocks",0)>0
        assert scan.get("Rows Removed by Index Recheck",0)>0
        expected=[n for n in range(3001,9201) if n%3==0 and n%19]
        assert db.execute(query).fetchone()==(len(expected),sum(expected))
    db.execute("rollback")


with psycopg.connect(autocommit=True,prepare_threshold=None) as db:
    check(db,False)
    check(db,True)
print("late null projection checks passed")
