"""Exercise multi-mask by-reference output under the normal SQL receiver."""
from decimal import Decimal
from uuid import UUID
import psycopg

def check(conn):
    conn.execute("begin")
    try:
        conn.execute("set local statement_timeout='7s'")
        conn.execute("set local plan_cache_mode=force_generic_plan")
        conn.execute("create temporary table page_wide(i int primary key, a text, b text, c text, id uuid, z bytea)")
        conn.execute("alter table page_wide alter column b set storage external")
        conn.execute("""insert into page_wide
          select i, case when i%5<>0 then repeat('z',i%129) end,
                 case when i=2 then repeat('Ю',6300) when i%3<>0 then repeat('Ю',i%11) end,
                 case when i=3 then repeat('q',21000) when i%4<>0 then repeat('k',128+i%9) end,
                 case when i%7<>0 then '00000000-0000-0000-0000-000000000001'::uuid end,
                 case when i%2=0 then decode('0001ff2a','hex') end
          from generate_series(1,131) i""")
        conn.execute("analyze page_wide")
        def row(i):
            return dict(i=i,a='z'*(i%129) if i%5 else None,
                        b='Ю'*6300 if i==2 else ('Ю'*(i%11) if i%3 else None),
                        c='q'*21000 if i==3 else ('k'*(128+i%9) if i%4 else None),
                        id=UUID(int=1) if i%7 else None,z=b'\x00\x01\xff*' if i%2==0 else None,
                        num=Decimal(i))
        # Chunks with high bits set, mixed reference lengths, a fixed-width
        # type (uuid), exactly eight variable outputs, and a short tail.
        names=(['a','i','a','z','b','i','num','c']*8
               +['b','a','i','num','i','z','i','a']*8
               +['a','i','id','c']*16
               +['i']*56+['b','a','num','z']*2+['a']*9)
        expr={'num':'i::numeric(12,3)'}
        def projection(names):
            return ', '.join(f"{expr.get(k,k)} as c{j}" for j,k in enumerate(names))
        def validate(got,ids,columns):
            assert len(got)==len(ids),(len(got),len(ids))
            for actual,i in zip(got,ids):
                values=row(i)
                assert len(actual)==len(columns)
                for j,(v,k) in enumerate(zip(actual,columns)):
                    assert v==values[k],(i,j,k)
        full=projection(names)
        q=f"select {full} from page_wide where i>=%s order by i limit 130"
        for binary,lo in ((False,1),(True,3),(False,129)):
            with conn.cursor() as cur:
                cur.execute(q,(lo,),binary=binary,prepare=True)
                validate(cur.fetchall(),range(lo,min(132,lo+130)),names)
        # Force a large detoasted copy, including a row wider than a fresh output region.
        huge=', '.join(f"c||'{i}'" for i in range(16))
        got=conn.execute(f"select {huge} from page_wide where i between 2 and 4 order by i").fetchall()
        assert len(got)==3
        for vals,i in zip(got,range(2,5)):
            c=row(i)['c']
            assert vals==tuple(c+str(k) if c is not None else None for k in range(16)),i
        # FETCH across the original 64-row boundary with a partial final block.
        short=names[:65]
        stmt=f"select {projection(short)} from page_wide order by i"
        conn.execute("declare page_hold no scroll cursor for "+stmt)
        offset=1
        for n in (1,62,2,63,10):
            rows=conn.execute(f"fetch forward {n} from page_hold").fetchall()
            validate(rows,range(offset,min(132,offset+n)),short)
            offset+=len(rows)
        assert offset==132
        conn.execute("close page_hold")
    finally:
        conn.execute("rollback")

with psycopg.connect(autocommit=True,prepare_threshold=None) as c:
    check(c)
print("wide byref masks, portal, growth and bind controls passed")
