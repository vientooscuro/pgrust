"""A residual on a middle input must hide that row from downstream joins."""

from uuid import uuid4
import psycopg
from psycopg.types.numeric import Int8


def check(db):
    x, d = ("tc_" + uuid4().hex for _ in range(2))
    db.execute("begin")
    try:
        db.execute("set local statement_timeout='8s'")
        db.execute("set local plan_cache_mode=force_generic_plan")
        db.execute("set local random_page_cost=1")
        db.execute("set local join_collapse_limit=1")
        for op in ("hashjoin", "mergejoin", "seqscan", "bitmapscan", "indexonlyscan"):
            db.execute(f"set local enable_{op}=off")
        db.execute(f'create table {x}(k int primary key, fk int, category text collate "C")')
        db.execute(f'create table {d}(k int primary key, fk int, category varchar(30) collate "C")')
        db.execute(f"""insert into {x} select i,nullif(((i-1)/3)%7,0),
            case i%3 when 0 then null when 1 then 'ё' else 'Ё' end from generate_series(1,280) as g(i)""")
        db.execute(f"""insert into {d} select i,i%6+1,case i when 1 then 'Ё' when 2 then 'ё'
            when 3 then null when 4 then 'ё ' else 'ё' end from generate_series(1,2200) as g(i) where i<>6""")
        db.execute(f"analyze {x}")
        db.execute(f"analyze {d}")
        accepted = {2, 5}

        def chain(mode):
            db.execute(f"set local enable_memoize={mode}")
            stmt = f"""select x.k as k_{mode},a.k,b.k,c.k from {x} x
                left join {d} a on a.k=x.fk
                left join {d} b on b.k=a.fk and b.category='ё'
                left join {d} c on c.k=b.fk
                order by x.k limit %s"""
            got = db.execute(stmt, (Int8(42),), prepare=True, binary=mode == "off").fetchall()
            exp = []
            for i in range(1, 43):
                key = ((i - 1) // 3) % 7
                a = key if 1 <= key <= 5 else None
                b = a + 1 if a and a + 1 in accepted else None
                c = b + 1 if b and b < 5 else None
                exp.append((i, a, b, c))
            assert got == exp, (got[:21], exp[:21])

        chain("on")
        db.execute("savepoint change")
        db.execute(f"update {d} set category='ё' where k=3")
        db.execute(f"update {d} set category='Ё' where k=2")
        accepted = {3, 5}
        chain("on")
        db.execute("rollback to savepoint change")
        db.execute("release savepoint change")
        accepted = {2, 5}
        chain("off")
        stmt = f"""select x.k,coalesce(x.fk,0) from {x} x where x.category='ё' order by x.k limit %s"""
        got = db.execute(stmt, (Int8(23),), prepare=True).fetchall()
        assert got == [(i, ((i - 1) // 3) % 7) for i in range(1, 70, 3)]
        print("middle predicate, rejected repeated keys, downstream nulls, unicode and row limit ok")
    finally:
        db.execute("rollback")


if __name__ == "__main__":
    with psycopg.connect(autocommit=True) as db:
        check(db)
