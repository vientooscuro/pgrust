"""Check a changing composite row descriptor and the PGRust admission override."""

import psycopg


def check(db):
    q = db.execute
    q("begin")
    try:
        q("set local statement_timeout='7s'")
        q("set local plan_cache_mode=auto")
        q("create temporary table array_descriptor_item(k int, v bigint)")
        q("insert into array_descriptor_item values (3,11),(2,29),(1,17)")
        q("""create function pg_temp.array_descriptor_filter(a pg_temp.array_descriptor_item[], lo int)
              returns pg_temp.array_descriptor_item[] language plpgsql stable as $$
              declare t pg_temp.array_descriptor_item[];
              begin
                  t := array(select x from unnest(a) x where x.k >= lo order by x.k desc);
                  return t;
              end $$""")
        base = """select (r[1]).k, (r[1]).v, cardinality(r) from
                (select pg_temp.array_descriptor_filter(array(select x from pg_temp.array_descriptor_item x),%s::int) r) s"""

        def read():
            assert q(base, (2,), prepare=True).fetchone() == (3, 11, 2)
            assert q(base, (9,), prepare=True).fetchone() == (None, None, 0)

        read()
        q("savepoint descriptor")
        q("alter table array_descriptor_item add column extra bigint default 33")
        read()
        assert q(
            """select ((pg_temp.array_descriptor_filter(array(select x from pg_temp.array_descriptor_item x),1))[1]).extra"""
        ).fetchone() == (33,)
        q("alter table array_descriptor_item drop column extra")
        read()
        q("rollback to savepoint descriptor")
        read()
        print("ok composite descriptor changes and rollback")
        if q("select current_setting('pgrust.gravity_admit', true)").fetchone()[0] is None:
            return
        # A new DO block runs its assignment through SPI without starting an outer select.
        q("savepoint gravity")
        q("set local pgrust.gravity_admit=shape")
        try:
            q("""do $$ declare a integer[]; v bigint;
                 begin v := coalesce((select sum(x) from unnest(a) x),17); end $$""")
        except psycopg.Error as exc:
            assert exc.sqlstate == "0A000" and "admission is off" in str(exc), exc.sqlstate
        else:
            raise AssertionError("shape mode did not reject the SPI expression")
        q("rollback to savepoint gravity")
        read()
        print("ok admission override")
    finally:
        q("rollback")


if __name__ == "__main__":
    with psycopg.connect(autocommit=True) as db:
        check(db)
