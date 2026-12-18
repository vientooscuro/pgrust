"""Exercise prepared SPI, cursor rejection, reentry and query invalidation."""
import psycopg

def check(db):
    db.execute("begin")
    try:
        db.execute("set local plan_cache_mode = force_generic_plan")
        db.execute("create temporary table spi_nums (id int primary key, amount int not null)")
        db.execute("insert into spi_nums select i, i * 2 from generate_series(1, 6) i")
        db.execute("""create function pg_temp.spi_recur(n int, bias int)
                      returns int language plpgsql stable as $$
                      declare result int;
                      begin
                          if n = 0 then return bias; end if;
                          select x.amount + pg_temp.spi_recur(n - 1, bias)
                              into strict result from pg_temp.spi_nums x where x.id = n;
                          return result;
                      end $$""")
        db.execute("""create function pg_temp.spi_scan(lo int, hi int)
                      returns int language plpgsql stable as $$
                      declare r record; result int := 0;
                      begin
                          for r in select id from pg_temp.spi_nums
                                   where id between lo and hi order by id
                          loop
                              result := result + pg_temp.spi_recur(r.id, 1);
                          end loop;
                          return result;
                      end $$""")
        db.execute("""create function pg_temp.spi_multi(n int)
                      returns int language plpgsql as $$
                      declare result int;
                      begin
                          execute 'select $1::int + 3; select $1::int + 7' into result using n;
                          return result;
                      end $$""")
        db.execute("""create function pg_temp.spi_dynamic(n int, many bool)
                      returns int language plpgsql as $$
                      declare r record; result int := 0; q text := 'select $1::int as x';
                      begin
                          if many then q := q || '; select 1'; end if;
                          for r in execute q using n loop
                              result := result + r.x;
                          end loop;
                          return result;
                      end $$""")
        def evaluate(sql, args=()):
            return db.execute(sql, args, prepare=True).fetchone()
        def expect_error(statement, arguments, expected):
            db.execute('savepoint spi_failure')
            try:
                evaluate(statement, arguments)
            except psycopg.Error as exc:
                assert exc.sqlstate == expected, (exc.sqlstate, expected)
                db.execute("rollback to savepoint spi_failure")
            else:
                raise AssertionError("expected SPI failure")
            db.execute("release savepoint spi_failure")
        loop = "select pg_temp.spi_scan(%s::int, %s::int)"
        recurse = "select pg_temp.spi_recur(%s::int, %s::int)"
        for n, bias in [(5, 1), (2, -8), (6, 2), (0, 0), (3, 4)]:
            assert evaluate(recurse, (n, bias)) == (n * (n + 1) + bias,)
        assert evaluate(recurse, (2, None)) == (None,)
        assert evaluate(loop, (2, 4)) == (41,)
        assert evaluate(loop, (5, 4)) == (0,)
        expect_error(recurse, (7, 5), 'P0002')
        assert evaluate(recurse, (2, 5)) == (11,)
        assert evaluate("select pg_temp.spi_multi(%s::int)", (10,)) == (17,)
        dynamic = "select pg_temp.spi_dynamic(%s::int, %s::boolean)"
        assert evaluate(dynamic, (13, False)) == (13,)
        expect_error(dynamic, (13, True), '42P11')
        assert evaluate(dynamic, (8, False)) == (8,)
        db.execute("savepoint changed_schema")
        db.execute("alter table spi_nums add column note text")
        db.execute("update spi_nums set amount = amount + 10 where id = 2")
        assert evaluate(recurse, (2, 0)) == (16,)
        assert evaluate(loop, (2, 4)) == (71,)
        db.execute("rollback to savepoint changed_schema")
        db.execute("set local plan_cache_mode = force_custom_plan")
        assert evaluate(recurse, (2, 0)) == (6,)
        assert evaluate(loop, (2, 4)) == (41,)
        print("SPI plan snapshots and nested cursor calls passed")
    finally:
        db.execute("rollback")

if __name__ == "__main__":
    with psycopg.connect(autocommit=True) as db:
        check(db)
