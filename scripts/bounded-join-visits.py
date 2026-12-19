"""Visit counts for bounded pages must not change amount, order or rescan semantics."""

from uuid import uuid4
from hashlib import sha256
import psycopg
from psycopg.types.numeric import Int4, Int8


def verify(conn):
    a, b = ("visits_" + uuid4().hex for _ in range(2))
    digest = sha256()
    conn.execute("begin")
    try:
        conn.execute("set local statement_timeout='5s'")
        for k in ("hashjoin", "mergejoin", "indexonlyscan", "seqscan"):
            conn.execute("set local enable_" + k + "=off")
        conn.execute(f"create table {a} (k integer primary key, g integer, fk integer)")
        conn.execute(f"create table {b} (k integer primary key, r integer, val text)")
        conn.execute(f"insert into {a} select i,i%127,nullif(i%151,0) from generate_series(1,1600)i")
        conn.execute(f"insert into {b} select i,i%127,'x'||i::text from generate_series(1,730)i")
        conn.execute(f"create index on {a}(g)")
        conn.execute(f"create index on {b}(r)")
        conn.execute(f"analyze {a}")
        conn.execute(f"analyze {b}")
        forms = [
            f"select x.k,y.k from {a} x left join {b} y on x.fk=y.r where x.g=%s order by x.k desc,y.k asc limit %s offset %s",
            f"select x.k,y.k from {a} x inner join {b} y on x.fk=y.k where x.g=%s and y.k>10 order by x.k desc limit %s offset %s",
            f"select x.k,x.fk from {a} x where x.g=%s or x.g=3 order by x.k desc limit %s offset %s",
        ]
        calls = 0
        for mode in ("force_generic_plan", "force_custom_plan"):
            conn.execute("set local plan_cache_mode=" + mode)
            for j, sql in enumerate(forms):
                conn.execute("set local enable_bitmapscan=" + ("on" if j == 2 else "off"))
                for g, n, off in (
                    (0, 24, 0),
                    (0, 63, 1),
                    (0, 64, 1),
                    (73, 1, 2),
                    (999, 6, 0),
                    (3, 64, 0),
                    (5, 65, 0),
                    (7, 0, 1),
                    (9, 3, 44),
                ):
                    got = conn.execute(sql, (Int4(g), Int8(n), Int8(off)), prepare=True).fetchall()
                    rows = []
                    for k in range(1600, 0, -1):
                        if k % 127 != g and not (j == 2 and k % 127 == 3):
                            continue
                        fk = k % 151 or None
                        if j == 0:
                            ys = [i for i in range(1, 731) if i % 127 == fk] or [None]
                            rows.extend((k, i) for i in ys)
                        elif j == 2 or (fk is not None and fk > 10):
                            rows.append((k, fk))
                    assert got == rows[off : off + n], (mode, j, g, n, off, len(got))
                    digest.update(repr(got).encode())
                    calls += 1
        print(calls, digest.hexdigest())
    finally:
        conn.execute("rollback")


if __name__ == "__main__":
    with psycopg.connect(autocommit=True) as conn:
        verify(conn)
