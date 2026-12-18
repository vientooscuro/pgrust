"""Exercise a single index loop through null-free, mixed and empty pages."""
import psycopg

def check(c):
    c.execute('begin')
    try:
        c.execute("set local statement_timeout='5s'")
        c.execute("set local enable_seqscan=off")
        c.execute("set local enable_bitmapscan=off")
        c.execute("set local enable_hashjoin=off")
        c.execute("set local enable_mergejoin=off")
        c.execute("set local plan_cache_mode=force_generic_plan")
        c.execute("create temporary table page_src(i int primary key, k int, val text, live bool)")
        c.execute("create temporary table page_dim(i int primary key, name text)")
        c.execute("""insert into page_src
            select i, i%31, 'V'||i::text, true from generate_series(1,512) i""")
        c.execute("""insert into page_dim select i,'Д'||i::text from generate_series(0,30) i""")
        c.execute("analyze page_src")
        c.execute("analyze page_dim")
        # 65 projected text columns so that the last value falls into a second chunk.
        fields = ','.join(f"case when a.i+{k}=0 then null else " + ('a.val' if k%2 else 'd.name') + ' end' for k in range(65))
        sql = f"""select a.i, a.k, {fields}
                  from page_src a left join page_dim d on d.i=a.k
                  where a.i >= %s::int and a.live order by a.i limit 50 offset 2"""
        def probe(start,mixed):
            got=c.execute(sql,(start,),binary=mixed,prepare=True).fetchall()
            rows=[]
            for i in range(start,513):
                if mixed and (i%7==0 or i%11==0): continue
                k=None if mixed and i%13==0 else i%31
                name=None if k is None or mixed and k in (9,23) else 'Д'+str(k)
                val=None if mixed and i%4==0 else 'V'+str(i)
                rows.append((i,k,*(val if j%2 else name for j in range(65))))
            assert got==rows[2:52],(start,mixed,len(got))
        probe(1,False)
        probe(489,False)
        c.execute("""update page_src set k=case when i%13<>0 then k end,
                  val=case when i%4<>0 then val end, live=case when i%7<>0 then i%11<>0 end""")
        c.execute("update page_dim set name=null where i=9")
        c.execute("delete from page_dim where i=23")
        for start in (1,202,508,513):
            probe(start,True)
    finally:
        c.execute("rollback")

with psycopg.connect(autocommit=True, prepare_threshold=None) as db:
    check(db)
print("single loop, binary, mixed nulls, page edges and rebinding passed")
