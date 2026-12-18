"""Synthetic first-use and rebinding checks for a filtered equality lookup."""
import psycopg

def check(db):
    db.execute("begin")
    try:
        db.execute("set local statement_timeout='5s'")
        db.execute("set local enable_seqscan=off")
        db.execute("set local enable_bitmapscan=off")
        db.execute("set local enable_hashjoin=off")
        db.execute("set local enable_mergejoin=off")
        db.execute("create temporary table page_driver(i int primary key, k int)")
        db.execute("insert into page_driver values (1,17),(2,5),(3,null),(4,-3)")
        db.execute("create temporary table page_buckets(k int, v int, accepted bool)")
        db.execute("create index on page_buckets(k)")
        db.execute("insert into page_buckets select i/4, i, i%2=1 from generate_series(0,8191) i")
        db.execute("insert into page_buckets select 17, i, i%2=1 from generate_series(8192,8215) i")
        db.execute("analyze page_driver")
        page="""select o.i, r.v from page_driver o left join lateral
                  (select b.v from page_buckets b where b.k=o.k and b.accepted and b.v>0
                     order by b.v desc limit 1) r on true
                 where o.i=%s::int limit 50"""
        many="""select b.v from page_driver o join page_buckets b on b.k=o.k
                where o.i=%s::int and b.accepted and b.v>0 limit 50"""
        def probe(peak):
            for key, value in ((1,peak),(2,23),(3,None),(4,None),(1,peak),(0,None)):
                got=db.execute(page,(key,),prepare=True).fetchall()
                assert got==([(key,value)] if key else []), (key,len(got))
            assert sorted(db.execute(many,(2,),prepare=True).fetchall()) == [(21,),(23,)]
            assert db.execute(many,(3,),prepare=True).fetchall()==[]
        db.execute("set local plan_cache_mode=force_custom_plan")
        assert db.execute(page,(1,),prepare=False).fetchone()==(1,8215)
        db.execute("analyze page_buckets")
        probe(8215)
        db.execute("set local plan_cache_mode=force_generic_plan")
        probe(8215)
        # Reusing a plan after a relation grows must never truncate its input.
        db.execute("insert into page_buckets select 17, i, i%2=1 from generate_series(8216,16383) i")
        probe(16383)
        db.execute("analyze page_buckets")
        probe(16383)
        # This outer emits several keys. Its lateral inner runs repeatedly.
        page_all=page.replace("where o.i=%s::int", "order by o.i")
        assert db.execute(page_all,(),prepare=False).fetchall()==[(1,16383),(2,23),(3,None),(4,None)]
        # A post-filter can discard the complete inner even at the peak.
        assert db.execute(page.replace("b.v>0", "b.v<0"),(1,),prepare=False).fetchall()==[(1,None)]
    finally:
        db.execute("rollback")

with psycopg.connect(autocommit=True,prepare_threshold=None) as db:
    check(db)
print("equality, missing, null, duplicates, rebind, growth, skew and repeated inner passed")
