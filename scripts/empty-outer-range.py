"""A finite probe may reject a whole outer range only after exhausting it."""

from datetime import datetime, timedelta, timezone
from uuid import uuid4

import psycopg
from psycopg.types.numeric import Int4


def verify(db):
    src, dst, seq = ("range_" + uuid4().hex for _ in range(3))
    db.execute("begin")
    try:
        db.execute("set local statement_timeout='7s'")
        for method in ("hashjoin", "mergejoin", "bitmapscan", "indexonlyscan", "seqscan", "memoize"):
            db.execute(f"set local enable_{method}=off")
        db.execute(f"create table {src} (id int primary key, ts timestamptz, tag int, ref int, live boolean)")
        db.execute(f"create index on {src} (ts) where live")
        db.execute(f"create table {dst} (id int primary key, label text)")
        db.execute(f"insert into {dst} values (1,'alpha'),(2,'beta')")
        db.execute(f"""insert into {src}
            select i,timestamptz '2024-01-01 00:00+00'+i*interval '1 minute',
                case when i=65 then 4 when i=75 then 5 when i=60 then null else 3 end,
                case when i=65 then 2 else 1 end,i<>74
            from generate_series(1,75) as t(i)""")
        db.execute(f"insert into {src} values (76,null,9,1,true)")
        db.execute(f"create sequence {seq}")
        db.execute(f"create index on {src} (ref)")
        clause = f" from {src} s left join {dst} t on t.id=s.ref where s.live and s.ts"
        cols = "select s.id as row_id, t.label as name"
        tail = " %s::timestamptz and s.tag=%s::int order by s.ts, t.label, s.id limit 20"

        def fetch(op, start, key, binary=False):
            when = datetime(2024, 1, 1, tzinfo=timezone.utc) + timedelta(minutes=start)
            cur = db.execute(
                cols + clause + op + tail, (when, None if key is None else Int4(key)),
                binary=binary, prepare=True,
            )
            assert [(c.name, c.type_code) for c in cur.description] == [("row_id", 23), ("name", 25)]
            return cur.fetchall()

        for mode in ("force_generic_plan", "force_custom_plan"):
            db.execute("set local plan_cache_mode=" + mode)
            assert fetch(">=", 33, 7) == []
            assert fetch(">=", 33, 9, True) == []
            assert fetch(">=", 33, None) == []
            assert fetch(">=", 65, 4) == [(65, "beta")]
            assert fetch(">", 65, 4) == []
            assert fetch("<=", 65, 4) == [(65, "beta")]
            assert fetch("<", 65, 4) == []
            assert fetch(">=", 1, 4, True) == [(65, "beta")]
            assert fetch(">=", 1, 5) == [(75, "alpha")]
            assert fetch(">=", 61, 3) == [(i, "alpha") for i in range(61, 74) if i != 65]
            assert fetch("<=", 64, 4) == []
            assert fetch(">=", 2, 4) == [(65, "beta")]
            grouped = f"""select s.id, t.n from {src} s
                left join (select id, count(*) as n from {dst} group by id) t on t.id=s.ref
                where s.live and s.ts >= %s and s.tag=%s order by s.ts desc limit 10"""
            when = datetime(2024, 1, 1, 0, 33, tzinfo=timezone.utc)
            for key, expected in [(8, []), (4, [(65, 1)]), (5, [(75, 1)])]:
                cur = db.execute(grouped, (when, Int4(key)), binary=True, prepare=True)
                assert [(c.name, c.type_code) for c in cur.description] == [("id", 23), ("n", 20)]
                assert cur.fetchall() == expected

            # Duplicate equality keys must be traversed in one direction.
            for order in ("asc", "desc"):
                query = f"""select s.id,t.label from {src} s left join {dst} t on t.id=s.ref
                    where s.ref=%s and s.tag=%s order by s.ref {order} limit 20"""
                assert db.execute(query, (Int4(1), Int4(7)), prepare=True).fetchall() == []
                assert db.execute(query, (Int4(1), Int4(5)), prepare=True).fetchall() == [(75, "alpha")]
            db.execute("savepoint visibility")
            db.execute(f"update {src} set tag=7 where id=60")
            assert fetch(">=", 33, 7) == [(60, "alpha")]
            db.execute(f"update {src} set live=false where id=60")
            assert fetch(">=", 33, 7) == []
            db.execute("rollback to savepoint visibility")
            db.execute("release savepoint visibility")
            assert fetch(">=", 33, 7) == []
        stmt = (cols + clause + ">=timestamptz '2024-01-01 01:11+00' "
                f"and nextval('{seq}')<0 order by s.ts,t.label limit 20")
        assert db.execute(stmt).fetchall() == []
        assert db.execute(f"select last_value from {seq}").fetchone() == (4,)
        print("range, grouping, nulls, boundaries, visibility, and volatile filter ok")
    finally:
        db.execute("rollback")


if __name__ == "__main__":
    with psycopg.connect(autocommit=True) as db:
        verify(db)
