"""Check prepared range functions across changes to a named composite result."""
import psycopg


def check(db, mode):
    db.execute("begin")
    try:
        db.execute("set local plan_cache_mode = " + mode)
        db.execute("create temporary table item (v bigint, k int)")
        db.execute("""create function pg_temp.sorted_items(a pg_temp.item[], wanted int)
                       returns text language plpgsql as $$
                       declare items pg_temp.item[];
                       begin
                           items := array(select x from unnest(a) x
                                          where x.k >= wanted order by x.k desc);
                           return items::text;
                       end $$""")
        prepared = (
            "select array(select x from unnest(%s::pg_temp.item[]) x "
            "where x.k >= %s::int order by x.k desc)::text",
            "select pg_temp.sorted_items(%s::pg_temp.item[], %s::int)",
        )

        def check_rows(values, expected):
            for query in prepared:
                for arg, want in ((None, "{}"), (values, expected)):
                    result = db.execute(query, (arg, 1), prepare=True).fetchone()
                    assert result == (want,), (mode, query, result, want)

        def original():
            check_rows('{"(11,1)","(22,2)"}', '{"(22,2)","(11,1)"}')

        original()
        db.execute("savepoint change_type")
        db.execute("alter table pg_temp.item add column extra int")
        check_rows('{"(11,1,3)","(22,2,4)"}', '{"(22,2,4)","(11,1,3)"}')
        db.execute("alter table pg_temp.item alter column extra type text")
        check_rows('{"(11,1,c)","(22,2,d)"}', '{"(22,2,d)","(11,1,c)"}')
        db.execute("alter table pg_temp.item drop column extra")
        original()
        db.execute("rollback to savepoint change_type")
        original()
    finally:
        db.execute("rollback")


if __name__ == "__main__":
    for choice in ("force_generic_plan", "force_custom_plan"):
        with psycopg.connect(autocommit=True) as conn:
            check(conn, choice)
    print("Prepared function row type checks passed")
