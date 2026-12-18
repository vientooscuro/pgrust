"""Skip an unread span only when the last requested attribute is NULL."""
import psycopg


def check(db):
    db.execute("begin")
    db.execute("set local statement_timeout='4s'")
    db.execute("""
        create temporary table sparse(
            id int, a text, b text, c text, d text, e text, f text, marker int,
            last_word bigint, last_ref uuid, last_text text
        )
    """)
    db.execute("alter table sparse alter column c set storage external")
    db.execute("alter table sparse alter column last_text set storage external")
    db.execute("""
        insert into sparse
        select i, case when i%3=0 then 'a' end, repeat('b',i%5),
            case when i%7=0 then repeat('c',9000) end, repeat('d',124),
            case when i%11=0 then 'e' end, repeat('f',i%8), i,
            case when i%5=0 then 9000000000::bigint+i end,
            case when i%6=0 then '11111111-1111-1111-1111-111111111111'::uuid end,
            case when i%9=0 then repeat('x',9000) when i%4=0 then '' end
        from generate_series(1,192) g(i)
    """)
    ids = range(1, 193)
    word = [(i, 9000000000 + i if i % 5 == 0 else None) for i in ids]
    ref = [(i, "11111111-1111-1111-1111-111111111111" if i % 6 == 0 else None) for i in ids]
    text = [(i, "x" * 9000 if i % 9 == 0 else "" if i % 4 == 0 else None) for i in ids]
    assert db.execute("select id, last_word from sparse order by id").fetchall() == word
    assert db.execute("select id, last_ref::text from sparse order by id").fetchall() == ref
    assert db.execute("select id, last_text from sparse order by id").fetchall() == text
    # The late projection may resume at a nonzero offset, but the early
    # walk must still find its full offset when its own final cell is NULL.
    assert db.execute("select id, last_word from sparse where id%2=0 order by id").fetchall() == word[1::2]
    assert db.execute("select id, last_text from sparse where last_word is null order by id").fetchall() == [
        row for row in text if row[0] % 5
    ]
    # Old tuples have no bitmap entry for a newly added attribute.
    db.execute("alter table sparse add column added bigint default 73")
    assert db.execute("select sum(added) from sparse").fetchone() == (192 * 73,)
    db.execute("rollback")


if __name__ == "__main__":
    with psycopg.connect(autocommit=True) as db:
        check(db)
    print("Sparse heap suffix checks passed")
