"""A positive WHERE can fold a strict test of the same unique lookup."""
import sys
import psycopg


def nodes(n):
    yield n
    for child in n.get("Plans", []):
        yield from nodes(child)


def probes(db, q):
    plan = db.execute("explain (format json) " + q).fetchone()[0][0]["Plan"]
    return sum(node.get("Relation Name") == "choices" for node in nodes(plan))


def fails(db, sql, code):
    db.execute("savepoint fails")
    try:
        db.execute(sql).fetchall()
    except psycopg.Error as e:
        assert e.sqlstate == code, (e.sqlstate, code)
    else:
        raise AssertionError(code)
    finally:
        db.execute("rollback to fails")


def check(db):
    db.execute("begin")
    try:
        db.execute("set local max_parallel_workers_per_gather = 0")
        db.execute("set local plan_cache_mode = force_generic_plan")
        db.execute("create temporary table choices(k int, v text, alt int)")
        db.execute("create unique index single_choice on choices(k)")
        db.execute("create temporary table entries(i int, k int, extra bool)")
        db.execute("""insert into choices
                    select i,case when i%5=0 then null when i%3=0 then 'no' else 'да' end,i-1
                    from generate_series(1,240) i""")
        db.execute("insert into choices values (null, 'x', -1), (null, 'y', -2)")
        db.execute("""insert into entries select i,case when i%13<>0 then i%301 end,i%17=0
                    from generate_series(0,2000) i""")
        db.execute("analyze choices")
        db.execute("analyze entries")
        exists = "exists (select 1 from choices s where s.k = e.k)"
        scalar = "(select s.v from choices s where s.k = e.k)"
        pair = f"({exists} and {scalar} <> 'no')"
        sql = f"select e.i from entries e where {pair} or e.extra order by e.i"
        def truth(i):
            k = i%301
            if i%13==0 or k == 0 or k > 240:
                return False
            return None if k%5==0 else k%3!=0

        expected = [(i,) for i in range(2001) if truth(i) or i%17==0]
        assert db.execute(sql, prepare=True).fetchall() == expected
        count = probes(db, sql)
        project = f"select {pair} from entries e order by e.i"
        assert db.execute(project).fetchall() == [(truth(i),) for i in range(2001)]
        neg = f"select e.i from entries e where not {pair} order by e.i"
        assert db.execute(neg).fetchall() == [(i,) for i in range(2001) if truth(i) is False]
        for variant in [
            sql.replace("where s.k", "where s.alt", 1),
            sql.replace("s.v from", "s.v collate \"C\" from"),
            sql.replace("select s.v from", "select s.v || random()::text from"),
            sql.replace("e.k) <>", "e.k limit 1) <>"),
            sql.replace("or e.extra", "or (1 / (e.i+1)) > 0"),
            sql.replace("or e.extra", "or random() > 0.5"),
        ]:
            assert variant != sql and probes(db, variant) >= 2
        dangerous = sql.replace("select s.v from", "select (1 / (s.k-1))::text from")
        fails(db, dangerous, "22012")
        db.execute("prepare live_pick as " + sql)
        assert db.execute("execute live_pick").fetchall() == expected
        db.execute("drop index single_choice")
        db.execute("insert into choices values (1,'different',1)")
        fails(db, "execute live_pick", "21000")
        db.execute("delete from choices where v='different'")
        db.execute("alter table choices add unique(k) deferrable initially deferred")
        db.execute("insert into choices values (1,'different',1)")
        fails(db, sql, "21000")
        return count
    finally:
        db.execute("rollback")


def price_guard(db):
    db.execute("begin")
    try:
        db.execute("set local plan_cache_mode = force_generic_plan")
        db.execute("set local max_parallel_workers_per_gather = 0")
        db.execute("create temporary table offers(k int unique, v text)")
        db.execute("create temporary table price_entries(i int, amount numeric, extra bool)")
        db.execute("insert into offers values (1,'ok'),(2,'ok'),(3,null),(4,'ok'),(5,'ok'),(6,'ok'),(7,'skip')")
        db.execute("""insert into price_entries values
                   (1,1,false),(2,0,false),(3,8,false),(4,'NaN',false),(5,'Infinity',false),
                   (6,'-Infinity',true),(7,1,false),(8,1,true),(9,null,true),(10,2,null)""")
        q = """select e.i from price_entries e where e.amount > 0 and
                  ((exists (select 1 from offers s where s.k=e.i)
                    and (select s.v from offers s where s.k=e.i) <> 'skip') or e.extra)
               order by e.i"""
        def scans(sql):
            root = db.execute("explain (format json) " + sql).fetchone()[0][0]["Plan"]
            return sum(n.get("Relation Name")=="offers" for n in nodes(root))

        original = [(1,), (4,), (5,), (8,)]
        assert db.execute(q, prepare=True).fetchall() == original
        db.execute("alter table offers add constraint required_value not null v not valid")
        assert scans(q) >= 2
        db.execute("update offers set v='ok' where v is null")
        db.execute("alter table offers validate constraint required_value")
        assert db.execute(q, prepare=True).fetchall() == [(1,), (3,), (4,), (5,), (8,)]
        db.execute("prepare priced_offers as " + q)
        valid = scans("execute priced_offers")
        for rhs in ("(1 / e.i)::numeric", "random()::numeric"):
            assert scans(q.replace("amount > 0", "amount > " + rhs)) >= 2
        db.execute("alter table offers alter column v drop not null")
        db.execute("update offers set v=null where k=3")
        assert scans("execute priced_offers") >= 2
        assert db.execute("execute priced_offers").fetchall() == original
        return valid
    finally:
        db.execute("rollback")


if __name__ == "__main__":
    with psycopg.connect(autocommit=True) as db:
        count = check(db)
        guarded = price_guard(db)
        print("Unique filter scans", count)
        if "--expect-fold" in sys.argv:
            assert count == 1 and guarded == 1, (count, guarded)
