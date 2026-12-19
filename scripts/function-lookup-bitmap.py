"""Small bitmap access, changed arguments, DML visibility and a residual filter."""

import psycopg


def check(db):
    q = db.execute
    q("begin")
    try:
        q("set local statement_timeout = '8s'")
        q("set local plan_cache_mode = auto")
        q("set local enable_seqscan = off")
        q("set local enable_indexscan = off")
        q("set local enable_indexonlyscan = off")
        q("set local enable_bitmapscan = on")
        q("create temporary table bitmap_probe(k int, val int)")
        q("insert into bitmap_probe select 1+(i-1)%800, i from generate_series(1,1600) as t(i)")
        q("create index bitmap_probe_key on bitmap_probe(k)")
        q("analyze bitmap_probe")
        q("""create function pg_temp.bitmap_probe_emit(rows_arg jsonb, check_arg int)
            returns jsonb language plpgsql stable as $$
            begin
                if check_arg is null then return null; end if;
                return rows_arg;
            end $$""")
        q("""create function pg_temp.bitmap_probe_find(wanted int, flag int)
            returns jsonb language sql stable as $$
                select pg_temp.bitmap_probe_emit(coalesce((
                    select jsonb_agg(val order by val desc)
                    from pg_temp.bitmap_probe where k=wanted
                ),'[]'::jsonb),flag)
            $$""")

        def expect(k, flag, want):
            got = q("select pg_temp.bitmap_probe_find(%s::int,%s::int)", (k, flag), prepare=True).fetchone()[
                0
            ]
            assert got == want, (k, flag, want, got)

        for k, v, w in (
            (1, 1, [801, 1]),
            (1, 1, [801, 1]),
            (3, 1, [803, 3]),
            (3, None, None),
            (800, 1, [1600, 800]),
            (None, 2, []),
            (0, 0, []),
            (1, 2, [801, 1]),
        ):
            expect(k, v, w)
        q("savepoint edited")
        q("update bitmap_probe set val=val+1000 where k=3")
        expect(3, 1, [1803, 1003])
        q("rollback to savepoint edited")
        expect(3, 1, [803, 3])
        q("create index bitmap_probe_other on bitmap_probe(val)")
        q("drop index bitmap_probe_key")
        q("set local enable_seqscan = on")
        expect(2, 0, [802, 2])
        q("create index bitmap_probe_replace on bitmap_probe(k)")
        q("set local enable_seqscan = off")
        expect(7, 2, [807, 7])
        q("""create function pg_temp.bitmap_probe_filter(wanted int, cutoff int)
            returns jsonb language sql stable as $$
                select pg_temp.bitmap_probe_emit(coalesce((
                    select jsonb_agg(val order by val desc)
                    from pg_temp.bitmap_probe where k=wanted and val>cutoff
                ),'[]'::jsonb),cutoff)
            $$""")
        for k, cutoff, want in ((1, 50, [801]), (2, 1, [802, 2]), (1, 900, []), (2, None, None)):
            got = q(
                "select pg_temp.bitmap_probe_filter(%s::int,%s::int)", (k, cutoff), prepare=True
            ).fetchone()[0]
            assert got == want, (k, cutoff, want, got)
        print("ok bitmap equality, sort, null, rollback, changed access and extra filter")
    finally:
        q("rollback")


if __name__ == "__main__":
    with psycopg.connect(autocommit=True) as db:
        check(db)
