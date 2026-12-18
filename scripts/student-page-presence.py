"""A strict late comparison can reject a NULL bit on full heap rows only."""
import psycopg


def check(db):
    db.execute("begin")
    try:
        db.execute("set local max_parallel_workers_per_gather=0")
        db.execute("set local statement_timeout='5s'")
        db.execute("""create temporary table people(
            i int, kind text not null, enabled bool, a text, b text, c text,
            d text, legacy text, e text, f text, g text, h text, j text, k text)""")
        db.execute("insert into people values (0,'p',true,'short',null,null,null,'obsolete')")
        db.execute("alter table people drop column legacy")
        db.execute("alter table people add column tag text default 'есть'")
        db.execute("alter table people add column note text")
        db.execute("alter table people alter column tag set storage external")
        db.execute("""insert into people
            select i, case when i%3=0 then 'q' else 'p' end, i%5<>0,
                   'а', case when i%23=0 then repeat('β',256) end, 'c',
                   case when i%2=0 then '' else repeat('d', i%131) end,
                   'e', null, 'g', 'h', null, case when i%7=0 then repeat('k',10000) end,
                   case when i%41=0 then 'есть' when i%113=0 then 'нет' end,
                   case when i%2=0 then 'after' end
            from generate_series(1,1640) as v(i)""")
        db.execute("analyze people")
        rows = [(0,"есть",None)] + [(i,"есть","after" if i%2==0 else None)
                                    for i in range(41,1641,41) if i%3]
        base = "select i,tag,note from people where tag='есть' and kind='p'"
        assert db.execute(base+" order by i").fetchall() == rows
        assert db.execute(base+" order by i limit 5 offset 1").fetchall() == rows[1:6]
        assert db.execute(base.replace("where", "where enabled and")+" order by i").fetchall() == [
            t for t in rows if not t[0] or t[0]%5]
        root = db.execute("explain (analyze, timing off, format json) "+base).fetchone()[0][0]["Plan"]
        assert root["Node Type"] == "Seq Scan"
        assert root["Actual Rows"] == len(rows) and root["Rows Removed by Filter"] == 1641-len(rows)
        assert db.execute('select count(*) from people where tag collate "C"=\'есть\'').fetchone() == (41,)
        assert db.execute("select count(*) from people where tag is distinct from 'есть'").fetchone() == (1600,)
        assert db.execute("select count(*) from people where tag='есть' or tag is null").fetchone() == (1627,)
        assert db.execute("select count(*) from people where coalesce(tag,'есть')='есть'").fetchone() == (1627,)

        db.execute("create temporary sequence seen")
        db.execute("select count(*) from people where case when nextval('seen')>0 then tag='есть' else false end")
        assert db.execute("select last_value from seen").fetchone() == (1641,)
        db.execute("savepoint errors")
        try:
            db.execute("select count(*) from people where case when tag is null then 1/(i-i)=0 else tag='есть' end")
        except psycopg.Error as error:
            assert error.sqlstate == "22012"
        else:
            raise AssertionError("a NULL row's error was skipped")
        db.execute("rollback to savepoint errors")

        db.execute("insert into people(i,kind,tag,note) values(1700,'p',repeat('я',9000),'long')")
        assert db.execute("select i,note from people where tag=repeat('я',9000)").fetchall() == [(1700,'long')]
        db.execute("set local plan_cache_mode=force_generic_plan")
        db.execute("prepare lookup(text) as "+base.replace("'есть'","$1")+" order by i")
        for _ in range(2):
            assert db.execute("execute lookup('есть')").fetchall() == rows
            assert not db.execute("execute lookup(null)").fetchall()
        db.execute("deallocate lookup")
        db.execute("prepare fixed as "+base+" order by i")
        assert db.execute("execute fixed").fetchall() == rows
        db.execute("savepoint rewritten")
        db.execute("truncate people")
        db.execute("insert into people(i,kind,tag,note) values(2,'p',null,'x'),(9,'p','есть','new')")
        assert db.execute("execute fixed").fetchall() == [(9,"есть","new")]
        db.execute("rollback to rewritten")
        assert db.execute("execute fixed").fetchall() == rows
        db.execute("deallocate fixed")
    finally:
        db.execute("rollback")


if __name__=="__main__":
    with psycopg.connect(autocommit=True,prepare_threshold=None) as db:
        check(db)
    print("strict text bitmap checks passed")
