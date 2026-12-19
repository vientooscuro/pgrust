"""Dedicated index and text edge probes. No data or schema survives the transaction."""

from uuid import uuid4
import psycopg
from psycopg.types.numeric import Int4, Int8


def check(db):
    src, dim, idx, pk, custom = ("qa_" + uuid4().hex for _ in range(5))
    db.execute("begin")
    try:
        db.execute("set local statement_timeout='10s'")
        db.execute("set local random_page_cost=1")
        db.execute("set local plan_cache_mode=force_generic_plan")
        for op in ("seqscan", "mergejoin", "hashjoin", "bitmapscan", "memoize"):
            db.execute(f"set local enable_{op}=off")
        db.execute(f"create table {src}(k int primary key, grp int, live boolean, fk int)")
        db.execute(f"""create table {dim}(label text, retired int, k int constraint {pk} primary key,
            category varchar(20) collate "C")""")
        db.execute(
            f"insert into {src} select i,i%20,i%3<>0,nullif(i%6,0) from generate_series(1,800) as g(i)"
        )
        db.execute(f"""insert into {dim} select 'v'||i,0,i,case i when 2 then 'OK' when 3 then null
            when 4 then 'ok ' else 'ok' end from generate_series(1,2500) as g(i) where i<>5""")
        db.execute(f"alter table {dim} drop column retired")
        db.execute(f"create index {idx} on {src}(grp,k)")
        db.execute(f"analyze {src}")
        db.execute(f"analyze {dim}")

        def walk(extra="", pred=lambda i: True):
            for g in (1, 0, 2, 17):
                stmt = f"""select x.k,y.k as matched from {src} x left join {dim} y on y.k=x.fk
                    where x.grp=%s {extra} order by x.k desc limit %s"""
                got = db.execute(stmt, (Int4(g), Int8(28)), prepare=True, binary=g == 1).fetchall()
                exp = [
                    (i, i % 6 if i % 6 not in (0, 5) else None)
                    for i in range(800, 0, -1)
                    if i % 20 == g and pred(i)
                ][:28]
                assert got == exp, (g, extra, got[:4], exp[:4])

        walk()
        db.execute(f"drop index {idx}")
        db.execute(f"create index {idx} on {src}(grp,k) where live")
        walk("and x.live", lambda i: i % 3 != 0)
        walk()
        db.execute(f"drop index {idx}")
        db.execute(f"create index {idx} on {src}(grp desc,k desc)")
        walk()

        def hit(k, exp):
            stmt = f"select x.k,y.k from {src} x left join {dim} y on y.k=x.fk where x.k=%s limit %s"
            got = db.execute(stmt, (Int4(k), Int8(64)), prepare=True, binary=True).fetchall()
            assert got == exp, (k, got, exp)

        hit(1, [(1, 1)])
        hit(5, [(5, None)])
        hit(6, [(6, None)])
        db.execute("savepoint ddl")
        db.execute(f"alter table {dim} drop constraint {pk}")
        db.execute(f"create unique index {pk} on {dim}(k) include(label)")
        hit(1, [(1, 1)])
        db.execute(f"drop index {pk}")
        db.execute(f"alter table {dim} add constraint {pk} unique(k) deferrable initially deferred")
        db.execute(f"insert into {dim}(k,label) values (1,'duplicate')")
        hit(1, [(1, 1), (1, 1)])
        db.execute("rollback to savepoint ddl")
        db.execute("release savepoint ddl")
        hit(1, [(1, 1)])
        db.execute("savepoint hot")
        db.execute(f"update {dim} set label='changed' where k=1")
        hit(1, [(1, 1)])
        db.execute(f"delete from {dim} where k=1")
        hit(1, [(1, None)])
        db.execute(f"insert into {dim}(k,label) values (1,'new')")
        hit(1, [(1, 1)])
        db.execute("rollback to savepoint hot")
        db.execute("release savepoint hot")

        db.execute("set local enable_indexonlyscan=off")

        def text(condition, keys, args=()):
            stmt = f"""select x.k,y.k,y.label from {src} x left join {dim} y
                on y.k=x.fk and {condition} order by x.k limit %s"""
            got = db.execute(stmt, (*args, Int8(12)), prepare=True).fetchall()
            exp = [(i, i % 6, "v" + str(i % 6)) if i % 6 in keys else (i, None, None) for i in range(1, 13)]
            assert got == exp, (condition, got, exp)

        text("y.category='ok'", {1})
        text("y.category is distinct from 'ok'", {2, 3, 4})
        text("y.category<>'ok'", {2, 4})
        for value, keys in (("ok", {1}), ("OK", {2}), (None, set()), ("ok ", {4})):
            text("y.category=%s", keys, (value,))
        db.execute(f'alter table {dim} alter column category type varchar(20) collate "POSIX"')
        text("y.category='ok'", {1})
        db.execute(f'create collation {custom} from "C"')
        db.execute(f"alter table {dim} alter column category type text collate {custom}")
        text("y.category='ok'", {1})
        db.execute(f'alter table {dim} alter column category type char(4) collate "C"')
        text("y.category='ok'", {1, 4})
        print(
            "prefix/partial index replacement, include, deferred duplicates, HOT, null, collations and bpchar ok"
        )
    finally:
        db.execute("rollback")


if __name__ == "__main__":
    with psycopg.connect(autocommit=True) as db:
        check(db)
