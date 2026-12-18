"""Exercise a literal page limit with changing data and bind values under the same prepared plan."""
import psycopg

def check(db):
    db.execute("begin")
    try:
        db.execute("set local statement_timeout='5s'")
        db.execute("set local enable_hashjoin=off")
        db.execute("set local enable_mergejoin=off")
        db.execute("set local enable_seqscan=off")
        db.execute("set local plan_cache_mode=force_generic_plan")
        db.execute("create temporary table page_facts(id int primary key, fk int, visible bool)")
        db.execute("create temporary table page_dim(id int primary key, v int)")
        db.execute("""insert into page_facts
            select i, case when i%11<>0 then i%47 end, case when i%7<>0 then i>1024 end
            from generate_series(1,4096) i""")
        db.execute("insert into page_dim select i, i*2 from generate_series(1,32)i")
        db.execute("analyze page_facts")
        db.execute("analyze page_dim")
        # A multicolumn projection with both null-extended and genuine null values.
        fields = ', '.join(f'coalesce(d{k%8}.v, -1)+{k}+$1' for k in range(96))
        joins = ' '.join(f'left join page_dim d{k} on d{k}.id=a.fk+{k}' for k in range(8))
        stmt = f"select a.id, {fields} from page_facts a {joins} where a.visible order by a.id limit 12 offset 3"
        db.execute(f"prepare page_lit(int) as {stmt}")
        dim = {i: 2 * i for i in range(1, 33)}
        for ix, p in enumerate((5, 8, 7, -1, 0)):
            if ix == 2:
                db.execute("delete from page_dim where id=4")
                db.execute("update page_dim set v=null where id=2")
                db.execute("update page_facts set visible=true where id=1")
                del dim[4], dim[2]
            eligible = ([1] if ix >= 2 else []) + [i for i in range(1025, 1100) if i % 7]
            def value(i, k):
                v = dim.get(i % 47 + k % 8, -1) if i % 11 else -1
                return v + k + p
            want = [(i, *(value(i, k) for k in range(96))) for i in eligible[3:15]]
            got = db.execute(f"execute page_lit({p})").fetchall()
            assert got == want, (ix, len(got))
    finally:
        db.execute("rollback")


if __name__ == "__main__":
    with psycopg.connect(autocommit=True, prepare_threshold=None) as db:
        check(db)
    print("Lookup page controls passed")
