"""Check SPI scalar results, fallbacks, DDL and exceptions using temporary objects."""

import psycopg


def check(db):
    q = db.execute
    q("begin")
    try:
        q("set local statement_timeout = '8s'")
        q("set local work_mem = '64kB'")
        q("set local plan_cache_mode = auto")
        q("create temporary table scalar_array_item(k int, v bigint)")
        q("create temporary table scalar_array_in(i int, a pg_temp.scalar_array_item[], wanted int)")
        body = """create or replace function pg_temp.scalar_array_eval(a pg_temp.scalar_array_item[], wanted int, fail bool)
              returns numeric language plpgsql stable as $$
              declare r pg_temp.scalar_array_item[]; total numeric; first_key integer;
              begin
                  r := array(select x from unnest(a) x where x.k >= wanted order by x.k desc);
                  total := coalesce((select sum(x.v) from unnest(r) x), 7);
                  first_key := coalesce((r[1]).k, 0);
                  if fail then perform 4 / (cardinality(r) - 9); end if;
                  return first_key * 100000 + cardinality(r) * 1000 + total;
              end $$"""
        q(body)
        rows = []
        expected = []
        cases = [
            ([], 1),
            (None, 1),
            ([2], 1),
            ([2], 3),
            ([3, 1, 2], 2),
            ([1, 3, 3], 1),
            (list(range(1, 9)), 2),
            (list(range(1, 10)), 1),
            ([], 1),
            ([9, 8, 4], None),
            (list(range(40, 0, -1)), 2),
            ([2], 1),
            ([], 2),
        ]
        for i, (keys, wanted) in enumerate(cases * 2):
            values = ",".join(f"row({k},{k - 3})::pg_temp.scalar_array_item" for k in (keys or []))
            array = "null" if keys is None else f"array[{values}]"
            rows.append(
                f"({i},{array}::pg_temp.scalar_array_item[],{wanted if wanted is not None else 'null'})"
            )
            kept = [k for k in (keys or []) if wanted is not None and k >= wanted]
            want = (max(kept) * 100000 + len(kept) * 1000 + sum(k - 3 for k in kept)) if kept else None
            expected.append((i, want))
        q("insert into scalar_array_in values " + ",".join(rows))
        sql = "select i,pg_temp.scalar_array_eval(a,wanted,i=%s::int) from scalar_array_in order by i"

        def scan(stop=-1):
            return q(sql, (stop,), prepare=True).fetchall()

        def expect(fallback=7):
            expected_rows = [(n, fallback if v is None else v) for n, v in expected]
            got = scan()
            assert got == expected_rows, [(a, b) for a, b in zip(got, expected_rows) if a != b][:3]

        expect()
        q("savepoint failed")
        try:
            scan(7)
        except psycopg.Error as exc:
            assert exc.sqlstate == "22012", exc.sqlstate
        else:
            raise AssertionError("division by zero not raised")
        q("rollback to savepoint failed")
        q("release savepoint failed")
        expect()
        q("savepoint replaced")
        q(body.replace("x), 7)", "x), 25)"))
        expect(25)
        q("rollback to savepoint replaced")
        q("release savepoint replaced")
        expect()
        q("discard plans")
        expect()
        for mode in ["force_generic_plan", "force_custom_plan", "auto"]:
            q("set local plan_cache_mode = " + mode)
            expect()

        q("""create function pg_temp.scalar_array_sum(a integer[]) returns bigint
            language plpgsql stable as $$
            declare v bigint;
            begin
              v := coalesce((select sum(x) from unnest(a) x), 8);
              return v;
            end $$""")
        for values, want in (
            ([], 8),
            ([None], 8),
            (None, 8),
            ([1, 2, 3], 6),
            ([2147483647, 2147483647], 4294967294),
            ([], 8),
        ):
            got = q("select pg_temp.scalar_array_sum(%s::integer[])", (values,), prepare=True).fetchone()[0]
            assert got == want, (got, want)
        print("ok array order, ties, null, 8/9 boundary, errors, savepoints, replan, modes and sums")
    finally:
        q("rollback")


if __name__ == "__main__":
    with psycopg.connect(autocommit=True) as db:
        check(db)
