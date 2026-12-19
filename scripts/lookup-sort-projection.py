"""Check scan projections and bounded sorted pages against known reference rows."""

import psycopg
from psycopg.types.numeric import Int4, Int8
from uuid import uuid4


def check(db):
    rel = "single_" + uuid4().hex
    db.execute("begin")
    try:
        db.execute("set local statement_timeout='8s'")
        for op in ("indexscan", "indexonlyscan", "bitmapscan"):
            db.execute(f"set local enable_{op}=off")
        db.execute(f'create table {rel}(k int primary key, grp int, rank int, label text collate "C")')
        db.execute(f"""insert into {rel} values (1,1,100,'aa'),(2,1,-2147483648,'AB'),
            (3,1,null,'bb'),(4,1,2147483647,null),(5,1,0,'bB'),(6,1,-15,'AB'),
            (7,2,10,'xx'),(8,2,-90,'zz'),(9,null,99,null)""")
        db.execute(f"analyze {rel}")
        ref = {
            1: (100, "aa"),
            2: (-2147483648, "AB"),
            3: (None, "bb"),
            4: (2147483647, None),
            5: (0, "bB"),
            6: (-15, "AB"),
            7: (10, "xx"),
            8: (-90, "zz"),
            9: (99, None),
        }

        def page(g, order, keys, n=5, binary=False):
            sql = f"""select k,rank,coalesce(label,'?') as name,rank is null as missing
                from {rel} where grp=%s order by {order} limit %s"""
            cur = db.execute(sql, (Int4(g) if g is not None else None, Int8(n)), prepare=True, binary=binary)
            assert [(x.name, x.type_code) for x in cur.description] == [
                ("k", 23),
                ("rank", 23),
                ("name", 25),
                ("missing", 16),
            ]
            rows = cur.fetchall()
            assert rows == [(i, ref[i][0], ref[i][1] or "?", ref[i][0] is None) for i in keys[:n]], (
                order,
                g,
                n,
                rows,
            )

        for mode in ("force_custom_plan", "force_generic_plan"):
            db.execute("set local plan_cache_mode=" + mode)
            for n in (0, 1, 3, 6, 64, 65):
                page(1, "rank asc nulls first", [3, 2, 6, 5, 1, 4], n)
                page(1, "rank desc nulls last", [4, 1, 5, 6, 2, 3], n, True)
            page(2, "rank asc nulls first", [8, 7])
            page(None, "rank desc nulls last", [])
            page(3, "rank desc nulls last", [])
            page(1, 'label collate "C" asc nulls last,k desc', [6, 2, 1, 5, 3, 4], 6)
            page(1, 'label collate "C" desc nulls first', [4, 3, 5], 3)
            page(1, "rank asc nulls last,k desc", [2, 6, 5, 1, 4, 3], 6)
            db.execute("savepoint edit")
            db.execute(f"update {rel} set rank=-16 where k=5")
            db.execute(f"delete from {rel} where k=4")
            ref[5] = (-16, "bB")
            page(1, "rank desc nulls last", [1, 6, 5, 2, 3])
            db.execute("rollback to savepoint edit")
            db.execute("release savepoint edit")
            ref[5] = (0, "bB")
            page(1, "rank desc nulls last", [4, 1, 5, 6, 2, 3], 6)
            sql = f"select k,coalesce(label,'?') as name from {rel} where k=%s limit %s"
            for k in (1, 4, 10, 7):
                got = db.execute(sql, (Int4(k), Int8(1)), prepare=True).fetchall()
                assert got == ([(k, ref[k][1] or "?")] if k in ref else [])
        print(
            "scan projections, filter before limit, nulls, int4 bounds, multiple sort keys, collation and rollback ok"
        )
    finally:
        db.execute("rollback")


if __name__ == "__main__":
    with psycopg.connect(autocommit=True) as db:
        check(db)
