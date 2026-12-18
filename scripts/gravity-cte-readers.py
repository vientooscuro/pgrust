"""Every aggregate over a CTE must retain its own cursor, filter, value and error point."""
import psycopg

def check(db):
    db.execute("begin")
    try:
        db.execute("set local statement_timeout = '5s'")
        db.execute("set local plan_cache_mode = force_generic_plan")
        db.execute("create temporary table page_lookup(k int, v int)")
        db.execute("""insert into page_lookup
                         select i % 17, case when i % 13 = 0 then null else i end
                         from generate_series(1, 1792) i""")
        db.execute("analyze page_lookup")
        # Each CTE reader has a distinct filter key and reads an independent aggregate cell.
        terms=','.join(f"(select sum(n) from cells where k={key})" for key in (16,0,3,5,11,18,7,1,12,15,10,9,2,4,6,8,14,13))
        query=f"""with cells as materialized (
                      select k, sum(v) as n from page_lookup where v <= %s::int group by k
                  )
                  select {terms} limit 1"""
        for bound,binary in ((1792,False),(0,True),(None,False),(54,True),(1792,True)):
            sums={}
            for i in range(1,1+(bound or 0)):
                if i%13: sums[i%17]=sums.get(i%17,0)+i
            expected=tuple(sums.get(key) for key in (16,0,3,5,11,18,7,1,12,15,10,9,2,4,6,8,14,13))
            got=db.execute(query,(bound,),prepare=True,binary=binary).fetchall()
            assert got==[expected],(bound,len(got))
        # A non-demanded sibling must never cause a division by zero.
        guards=','.join(f"case when %s::bool then (select sum(v/(k-{k})) from cells) end" for k in range(5))
        guarded=f"with cells as materialized (select k,v from page_lookup) select {guards}"
        assert db.execute(guarded,(False,)*5,prepare=True).fetchone()==(None,)*5
        db.execute("savepoint page_guard")
        try:
            db.execute(guarded,(False,False,False,True,False),prepare=True).fetchall()
        except psycopg.Error as e:
            assert e.sqlstate=="22012",e.sqlstate
        else:
            raise AssertionError('missing division by zero')
        finally:
            db.execute("rollback to savepoint page_guard")
        # A materialized producer with observable effects runs exactly once in source order.
        db.execute("create temporary sequence page_tickets")
        probes=','.join(f"(select sum(t) from cells where k={k})" for k in (3,1,4,0,2,3))
        row=db.execute(f"""with cells as materialized (
                          select i % 5 k, nextval('page_tickets') t from generate_series(1,25) i)
                          select {probes}""").fetchone()
        assert row==tuple(sum(i for i in range(1,26) if i%5==k) for k in (3,1,4,0,2,3))
        assert db.execute("select currval('page_tickets')").fetchone()==(25,)
    finally:
        db.execute("rollback")

with psycopg.connect(autocommit=True,prepare_threshold=None) as db: check(db)
print("CTE readers, distinct aggregate cells, skipped errors, rebind and volatile producer passed")
