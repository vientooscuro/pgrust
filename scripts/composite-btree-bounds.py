"""Unsigned OID and signed int4 probes with leading ties, suffixes, splits and nulls."""

import hashlib


def expected():
    keys = [0, 1, 7, (1 << 31) - 1, 1 << 31, (1 << 31) + 7, (1 << 32) - 1, None]
    for kind in ("oid", "integer"):

        def key(x):
            if kind == "integer" and x is not None and x >= (1 << 31):
                return x - (1 << 32)
            return x

        parts = [
            "when " + str(i) + " then '" + str(key(x)) + "'::" + kind
            for i, x in enumerate(keys)
            if x is not None
        ]
        choose = "case i%8 " + " ".join(parts) + " else null end"
        rows = [(i, key(keys[i % 8]), i // 8 % 13 - 6, bool(i // 104 % 2)) for i in range(1, 6401)]
        table = "word_key_" + kind
        yield (
            f"""create temporary table {table} as select i as id,
            {choose} as a, ((i/8)%13-6)::smallint as b, ((i/104)%2=1) as c
            from generate_series(1,6400) g(i)""",
            None,
        )
        yield f"create unique index on {table}(a,b,c,id)", None
        yield "analyze " + table, None
        for x in [key(i) for i in (0, 1 << 31, (1 << 32) - 1, 2, None)]:
            cond = "a is null" if x is None else "a='" + str(x) + "'::" + kind
            for tail, test in [
                ("b=0::smallint and c=true", lambda b, c: b == 0 and c),
                ("b>(-4)::smallint", lambda b, c: b > -4),
                ("b<=(-4)::smallint", lambda b, c: b <= -4),
            ]:
                wanted = sorted((b, c, i) for i, a, b, c in rows if a == x and test(b, c))
                for order, v in [("b,c,id", wanted), ("b desc,c desc,id desc", wanted[::-1])]:
                    yield f"select b,c,id from {table} where {cond} and {tail} order by {order}", v


def check(db):
    run = db.execute
    run("begin")
    try:
        run("set local statement_timeout='12s'")
        run("set local enable_seqscan=off")
        run("set local enable_bitmapscan=off")
        run("set local max_parallel_workers_per_gather=0")
        count = 0
        sha = hashlib.sha256()
        for query, want in expected():
            cur = run(query, prepare=False)
            if want is None:
                continue
            got = cur.fetchall()
            assert got == want, (count, len(got), len(want))
            count += 1
            sha.update(str(got).encode())
        print("ok", count, sha.hexdigest()[:20])
    finally:
        run("rollback")


if __name__ == "__main__":
    import psycopg

    with psycopg.connect(autocommit=True, prepare_threshold=None) as db:
        check(db)
