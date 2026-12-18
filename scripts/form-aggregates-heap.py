"""Nullable varlena walks must preserve the next attribute and toasted values."""
import psycopg


def check(db):
    db.execute("begin")
    db.execute("set local statement_timeout = '4s'")
    db.execute("""
        create temporary table payloads(
            id integer, prefix text, flag boolean, obsolete text, body text,
            amount bigint, detail text, suffix text, tail integer, ending text
        )
    """)
    db.execute("alter table payloads alter column detail set storage external")
    db.execute("""
        insert into payloads
        select i, case when i%4<>0 then repeat('a',i%3) end,
               case when i%3<>0 then i%2=1 end,
               case when i%5<>0 then repeat('x',i%198) end,
               case when i%7<>0 then repeat('b',124+i%7) end,
               i::bigint*1000003,
               case when i%17=0 then repeat('external',1050)
                    when i%4=1 then 'hi' end,
               case when i%5<>1 then repeat('z',i%151) end,
               1000-i, case when i%11=0 then '' end
        from generate_series(1,513) as g(i)
    """)
    db.execute("alter table payloads drop column obsolete")
    db.execute("insert into payloads(id,amount,tail) values (514,42,486)")

    def expected(i):
        return (i, "a"*(i%3) if i%4 else None, bool(i%2) if i%3 else None,
                "b"*(124+i%7) if i%7 else None, i*1000003,
                "external"*1050 if i%17==0 else "hi" if i%4==1 else None,
                "z"*(i%151) if i%5!=1 else None, 1000-i, "" if i%11==0 else None)

    rows = [expected(i) for i in range(1,514)]
    rows.append((514, None, None, None, 42, None, None, 486, None))
    query = "select id,prefix,flag,body,amount,detail,suffix,tail,ending from payloads"
    assert db.execute(query + " order by id").fetchall() == rows
    # Resume the late walk only for rows surviving the nullable prefix.
    filtered = db.execute(query + " where prefix is null or prefix='' order by id")
    assert filtered.fetchall() == [r for r in rows if not r[1]]
    # Walk past short, long and external headers without selecting their contents.
    totals = db.execute("select count(*),sum(tail) from payloads where amount>42").fetchone()
    assert totals == (513, sum(r[7] for r in rows if r[4]>42))
    # The first tuple on a fresh page ends exactly at the page boundary
    # (24-byte header, NULL bitmap, seven-byte prefix, one-byte ending).
    db.execute("create temporary table edge(flag boolean, prefix text, ending text)")
    db.execute("insert into edge values (null,'abcdef',''), (true,'abcde','')")
    assert db.execute("select ending from edge").fetchall() == [("",), ("",)]
    # Force both aligned and padded 4-byte headers with a zero low byte.
    db.execute("create temporary table wide(flag boolean, prefix text, body text, tail int)")
    db.execute("alter table wide alter column body set storage plain")
    db.execute("""
        insert into wide
        select null, repeat('a', i), repeat('b', 124), i
        from generate_series(0,7) as g(i)
    """)
    assert db.execute("select body,tail from wide order by tail").fetchall() == [
        ("b"*124, i) for i in range(8)
    ]
    db.execute("rollback")


if __name__ == "__main__":
    with psycopg.connect(autocommit=True) as db:
        check(db)
    print("Nullable heap variable-length checks passed")
