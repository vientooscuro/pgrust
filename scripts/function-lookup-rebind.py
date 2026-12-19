"""Exercise cached SQL function lookups with short and long bindings, skew and DDL."""

import psycopg


def check(db):
    q = db.execute
    q("begin isolation level serializable")
    try:
        q("set local statement_timeout = '8s'")
        q("set local plan_cache_mode = auto")
        q("set local enable_seqscan = off")
        q("set local enable_indexscan = off")
        q("set local enable_indexonlyscan = off")
        q("set local enable_bitmapscan = on")
        q("create temporary table cached_probe(k int, v int)")
        q("insert into cached_probe select 1+(i-1)%800,i from generate_series(1,1600) as t(i)")
        q("create index cached_probe_keys on cached_probe(k)")
        q("analyze cached_probe")

        def install(bias):
            q(f"""create or replace function pg_temp.cached_probe_emit(n bigint, token text)
                returns bigint language plpgsql stable as $$
                begin return n + octet_length(token) + {bias}; end $$""")

        install(0)

        def make(name, table="cached_probe"):
            q(f"""create function pg_temp.cached_probe_{name}(wanted int, token text)
                returns bigint language sql stable as $$
                  select pg_temp.cached_probe_emit(coalesce((select sum(v)
                    from pg_temp.{table} where k=wanted), -1::bigint), token)
                $$""")

        def expect(name, k, token, total, bias=0):
            want = None if token is None else total + len(token.encode()) + bias
            got = q(
                f"select pg_temp.cached_probe_{name}(%s::int,%s::text)", (k, token), prepare=True
            ).fetchone()[0]
            assert got == want, (name, k, len(token or ""), want, got)

        make("forced")
        expect("forced", 1, "a", 802)
        q("set local plan_cache_mode = force_generic_plan")
        expect("forced", 2, "x", 804)
        q("set local plan_cache_mode = auto")
        expect("forced", 3, "abc", 806)
        expect("forced", 3, "abc", 806)

        make("auto")
        for k, token, total in (
            (1, "a", 802),
            (1, "a", 802),
            (2, "x", 804),
            (2, "x", 804),
            (None, "q", -1),
            (12, None, 824),
            (20, "я" * 2500, 840),
        ):
            expect("auto", k, token, total)
        # Same transaction, same prepared outer statement, different row budgets.
        stmt = """select k,pg_temp.cached_probe_auto(k,'a') from generate_series(1,50) g(k)
                  order by k limit %s::int"""
        for n in (0, 1, 2, 5, 6, 12, 50):
            got = q(stmt, (n,), prepare=True).fetchall()
            assert got == [(k, 801 + 2 * k) for k in range(1, n + 1)], (n, len(got))

        # One int4 image (13 bytes), the second type and null marker (5),
        # then the text image (4-byte header). Exact and oversized keys.
        for name, n in (("edge", 4074), ("long", 4075)):
            make(name)
            for k in (1, 1, 2, 2, 61):
                expect(name, k, "x" * n, 800 + 2 * k)
        q("savepoint changed")
        q("update cached_probe set v=v+1000 where k=1")
        expect("auto", 1, "a", 2802)
        install(20)
        expect("auto", 1, "a", 2802, 20)
        q("rollback to savepoint changed")
        q("release savepoint changed")
        expect("auto", 1, "a", 802)
        q("drop index cached_probe_keys")
        q("set local enable_seqscan = on")
        expect("auto", 44, "a", 888)
        q("create index cached_probe_other on cached_probe(k)")
        q("set local enable_seqscan = off")
        q("discard plans")
        expect("auto", 2, "a", 804)
        q("set local plan_cache_mode = force_custom_plan")
        expect("auto", 7, "x", 814)
        q("set local plan_cache_mode = auto")
        expect("auto", 8, "q", 816)

        q("create temporary table cached_probe_skewed(k int, v int)")
        q("insert into cached_probe_skewed values (1,9)")
        q("insert into cached_probe_skewed select 2, i from generate_series(1,300) as t(i)")
        q("create index cached_probe_skewed_keys on cached_probe_skewed(k)")
        q("analyze cached_probe_skewed")
        for name, a, b in (("cold", 1, 2), ("hot", 2, 1)):
            make(name, "cached_probe_skewed")
            for k in (a, b, b, b, a, None):
                expect(name, k, "z", {1: 9, 2: 45150, None: -1}[k])
        print("ok auto/forced, duplicate keys, limits, byte boundary, update, DDL, skew in both directions")
    finally:
        q("rollback")


if __name__ == "__main__":
    with psycopg.connect(autocommit=True) as db:
        check(db)
