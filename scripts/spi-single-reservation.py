"""Repeated scalar plans may open a real producer in the middle of the same scan."""

import psycopg


def check(db):
    db.execute("begin")
    try:
        db.execute("set local statement_timeout = '8s'")
        db.execute("set local work_mem = '64kB'")
        db.execute("set local plan_cache_mode = force_generic_plan")
        db.execute("create temporary table grant_item(k int, v bigint)")
        db.execute("create temporary table grant_batch(i int, a pg_temp.grant_item[], wanted int)")
        source = """create or replace function pg_temp.grant_total(a pg_temp.grant_item[], wanted int, fail bool)
                    returns numeric language plpgsql stable as $$
                    declare r pg_temp.grant_item[]; total numeric;
                    begin
                        r := array(select x from unnest(a) x where x.k >= wanted order by x.k desc);
                        total := coalesce((select sum(x.v) from unnest(r) x), -7);
                        if fail then perform 15 / (cardinality(r) - 9); end if;
                        return total + cardinality(r) * 10000;
                    end $$"""
        db.execute(source)
        batches = []
        answers = []
        shape = [
            (0, 1),
            (0, 1),
            (1, 1),
            (0, 0),
            (8, 5),
            (9, 1),
            (0, 0),
            (64, 3),
            (1, 2),
            (0, 1),
            (2, 1),
            (9, 1),
            (0, 1),
            (1, 0),
        ]
        for i, (n, wanted) in enumerate(shape * 2):
            items = ",".join(f"row({j},{j - 3})::pg_temp.grant_item" for j in range(1, n + 1))
            batches.append(f"({i},array[{items}]::pg_temp.grant_item[],{wanted})")
            kept = [j - 3 for j in range(1, n + 1) if j >= wanted]
            answers.append((i, 10000 * len(kept) + sum(kept) if kept else None))
        db.execute("insert into grant_batch values " + ",".join(batches))
        query = "select i, pg_temp.grant_total(a, wanted, i = %s::int) from grant_batch order by i"

        def expected(default=-7):
            return [(i, default if val is None else val) for i, val in answers]

        def scan(stop=-1):
            return db.execute(query, (stop,), prepare=True).fetchall()

        assert scan() == expected()
        db.execute("savepoint failed_run")
        try:
            scan(5)
        except psycopg.Error as exc:
            assert exc.sqlstate == "22012", exc.sqlstate
        else:
            raise AssertionError("expected division by zero after the fallback producer")
        finally:
            db.execute("rollback to savepoint failed_run")
            db.execute("release savepoint failed_run")
        assert scan() == expected()

        db.execute("savepoint changed_body")
        db.execute(source.replace(", -7)", ", -901)"))
        assert scan() == expected(-901)
        db.execute("rollback to savepoint changed_body")
        db.execute("release savepoint changed_body")
        assert scan() == expected()
        db.execute("discard plans")
        assert scan() == expected()

        db.execute("declare grant_scroll scroll cursor for " + query.replace("%s::int", "-1"))
        assert db.execute("fetch forward 12 from grant_scroll").fetchall() == expected()[:12]
        db.execute("move absolute 0 in grant_scroll")
        assert db.execute("fetch forward all from grant_scroll").fetchall() == expected()
        db.execute("close grant_scroll")
        print("ok repeated scalar, delayed fallback, exception, body invalidation and rewind")
    finally:
        db.execute("rollback")


if __name__ == "__main__":
    with psycopg.connect(autocommit=True) as connection:
        check(connection)
