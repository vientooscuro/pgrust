"""Exercise generic prepared set readers with changing cardinalities, empty input and SQL errors."""

import json

import psycopg


def check(db):
    q = db.execute
    q("begin")
    try:
        q("set local statement_timeout = '15s'")
        q("set local plan_cache_mode = force_generic_plan")
        q("set local max_parallel_workers_per_gather = 0")
        body = """
            with x as materialized (
                select n::int as n from jsonb_array_elements_text(items) a(n)
            ), y as materialized (
                select v from unnest(weights) a(v)
            )
            select coalesce((select sum(n) from x), 0) +
                   coalesce((select sum(v) from y), 0) +
                   (select count(*) from x where n is null)
        """
        q(f"""create function pg_temp.set_total(items jsonb, weights int[])
               returns bigint language plpgsql as $$
               declare total bigint;
               begin
                   select t.amount into total from ({body}) t(amount);
                   return total;
               end $$""")
        direct = body.replace("items", "%s::jsonb").replace("weights", "%s::int[]")
        nested = "select pg_temp.set_total(%s::jsonb, %s::int[])"
        for variant, statement in (("direct", direct), ("nested", nested)):
            for n in (0, 1, 3, 16000, 7):
                values = [None if (i % 3 == 1) else i for i in range(n)]
                items = json.dumps(values)
                weights = list(range(n // 2))
                actual = q(statement, (items, weights), prepare=True).fetchone()
                expected = sum(1 if v is None else v for v in values) + sum(weights)
                assert actual == (expected,), (variant, n, actual, expected)
            for data, code in (('{"wrong": 1}', "22023"), ('["bad"]', "22P02")):
                q("savepoint errors")
                try:
                    q(statement, (data, [1, 3]), prepare=True).fetchone()
                    raise AssertionError((variant, code))
                except psycopg.Error as e:
                    assert e.sqlstate == code, (variant, e.sqlstate)
                q("rollback to savepoint errors")
                q("release savepoint errors")
            assert q(statement, (None, None), prepare=True).fetchone() == (0,)
            assert q(statement, ("[1,2]", [4]), prepare=True).fetchone() == (7,)
            print(variant, "empty, small, large, error and reuse ok", flush=True)
        q("""create function pg_temp.inner_total(cutoff int)
               returns bigint language plpgsql as $$
               declare total bigint;
               begin
                   with y(k) as materialized (values (1),(2),(2),(3)),
                   x as materialized (
                       select n::int as n from jsonb_array_elements_text(
                           (select jsonb_agg(k order by k) from y where k<=cutoff)
                       ) a(n)
                   )
                   select sum((select count(*) from x where x.n=y.k))
                   into total from y;
                   return total;
               end $$""")
        for bound, expected in ((0, 0), (2, 5), (3, 6), (1, 1)):
            assert q("select pg_temp.inner_total(%s::int)", (bound,), prepare=True).fetchone() == (
                expected,
            )
        print("repeated internal array ok", flush=True)
        q("""create function pg_temp.external_total(items jsonb)
               returns bigint language plpgsql as $$
               declare total bigint;
               begin
                   with y(k) as materialized (values (1),(2),(2),(3)),
                   x as materialized (
                       select n::int as n from jsonb_array_elements_text(items) a(n)
                   )
                   select sum((select count(*) from x where x.n=y.k))
                   into total from y;
                   return total;
               end $$""")
        for n in (0, 4, 16000, 8):
            items = json.dumps([1, 2, 2, 3] * (n // 4))
            actual = q(
                "select pg_temp.external_total(%s::jsonb)", (items,), prepare=True
            ).fetchone()
            assert actual == (6 * (n // 4),), (n, actual)
        print("resized external array ok", flush=True)
    finally:
        q("rollback")


if __name__ == "__main__":
    with psycopg.connect(autocommit=True) as db:
        check(db)
