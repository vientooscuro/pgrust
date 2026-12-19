"""Small page scans must survive relcache changes, rebinding and deferred uniqueness."""

import psycopg


def heap(db):
    db.execute("create temporary table page_heap(id int, k int, enabled bool, memo text)")
    db.execute("analyze page_heap")
    sql = """select id, lower(memo collate "C") as label from page_heap
             where k=%s::int and enabled order by label nulls last, id limit 5"""

    def fetch(k):
        return db.execute(sql, (k,), prepare=True).fetchall()

    assert fetch(7) == fetch(None) == []
    db.execute("insert into page_heap values (1,7,true,'ALPHA'),(2,9,null,'disabled'),(3,7,true,null)")
    assert fetch(7) == [(1,"alpha"), (3,None)]
    assert fetch(9) == []
    # Grow well past the physical guard with the same query and old statistics.
    db.execute("insert into page_heap select n,7,false,repeat('q',512) from generate_series(4,259) n")
    db.execute("""insert into page_heap values (260,9,true,'NEW'),(261,7,true,'AAA'),
                  (262,7,true,'ALPHA'),(263,9,false,'no'),(264,7,true,'zz')""")
    assert fetch(9) == [(260,"new")]
    assert fetch(7) == [(261,"aaa"), (1,"alpha"), (262,"alpha"), (264,"zz"), (3,None)]
    db.execute("truncate page_heap")
    assert fetch(7) == fetch(9) == []
    db.execute("alter table page_heap alter column memo set storage external")
    db.execute("insert into page_heap values (10,7,true,repeat('Z', 32768))")
    assert fetch(7) == [(10,"z"*32768)]


def index(db):
    for option in ("enable_seqscan", "enable_indexonlyscan", "enable_bitmapscan", "enable_hashjoin", "enable_mergejoin"):
        db.execute("set local " + option + " = off")
    db.execute("create temporary table page_key(id int primary key, k int, t text, live bool, unique(k,t))")
    db.execute("create temporary table page_names(id int primary key, note text)")
    db.execute("""insert into page_key select i, i/4, (i%4)::text, i%5<>0 from generate_series(0,359) i""")
    db.execute("insert into page_key values (400,100,null,true),(401,100,null,true)")
    db.execute("insert into page_names values (4,'four')")
    db.execute("analyze page_key")
    db.execute("analyze page_names")
    sql = """select a.id, b.note from page_key a left join page_names b on b.id=a.k
             where a.id=%s::int and a.live order by a.t, a.id limit 7"""
    for i, expected in ((17, [(17,"four")]), (25, []), (44, [(44,None)]), (None, []), (17, [(17,"four")])):
        assert db.execute(sql, (i,), prepare=True).fetchall() == expected

    def keys(condition, *args):
        query = "select id from page_key where " + condition + " and live order by id limit 7"
        return db.execute(query, args, prepare=True).fetchall()

    assert keys("k=%s::int and t=%s::text", 4, "1") == [(17,)]
    assert keys("k=%s::int and t=%s::text", 100, None) == []
    assert keys("k=%s::int and t is null", 100) == [(400,), (401,)]
    assert keys("k=%s::int", 4) == [(16,), (17,), (18,), (19,)]
    db.execute("alter table page_key drop constraint page_key_k_t_key")
    db.execute("alter table page_key add unique(k,t) deferrable initially deferred")
    db.execute("insert into page_key values (402,4,'1',true)")
    assert keys("k=%s::int and t=%s::text", 4, "1") == [(17,), (402,)]


with psycopg.connect(autocommit=True, prepare_threshold=None) as db:
    db.execute("begin")
    try:
        db.execute("set local statement_timeout = '5s'")
        db.execute("set local plan_cache_mode = force_generic_plan")
        heap(db)
        index(db)
    finally:
        db.execute("rollback")
print("compact heap and point scans, growth, external data, partial keys and deferred duplicates passed")
