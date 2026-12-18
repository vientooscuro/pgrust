"""Exercise all truth values on a bounded unique probe, including null extension."""

from itertools import product
from uuid import uuid4

import psycopg


def sql_and(*values):
    return False if False in values else None if None in values else True


def sql_or(*values):
    return True if True in values else None if None in values else False


def check(db):
    tag = "logic_" + uuid4().hex
    source, dim = tag + "_s", tag + "_d"
    db.execute("begin")
    try:
        db.execute("set local statement_timeout = '10s'")
        for node in ("mergejoin", "hashjoin", "seqscan", "bitmapscan", "indexonlyscan"):
            db.execute(f"set local enable_{node} = off")
        db.execute(f"create table {source}(id int primary key, fk int, a bool, b bool)")
        db.execute(f"create table {dim}(id int primary key, c bool)")
        db.execute(f"insert into {dim} values (1,false),(2,true)")
        db.execute(f"insert into {dim} select i,false from generate_series(4,900)i")
        values = (None, False, True)
        expected = []
        with db.cursor() as cur:
            for i, (a, b, c) in enumerate(product(values, repeat=3), 1):
                fk = 3 if c is None else 1 + int(c)
                cur.execute(f"insert into {source} values (%s,%s,%s,%s)", (i, fk, a, b))
                expected.append(
                    (
                        i,
                        sql_and(a, b, c),
                        sql_or(a, b, c),
                        sql_and(sql_or(a, b), c),
                        None if c is None else not c,
                        next((x for x in (c, a, b) if x is not None), None),
                        sql_or(sql_and(a, b), c),
                    )
                )
        db.execute(f"analyze {source}")
        db.execute(f"analyze {dim}")
        select = f"""select s.id, s.a and s.b and d.c, s.a or s.b or d.c,
                             (s.a or s.b) and d.c, not d.c,
                             coalesce(d.c,s.a,s.b), (s.a and s.b) or d.c
                      from {source} s left join {dim} d on d.id = s.fk
                      order by s.id limit %s::bigint"""
        for mode in ("force_custom_plan", "force_generic_plan"):
            db.execute(f"set local plan_cache_mode = {mode}")
            for n in [27, 1, 0, 9, 27]:
                assert db.execute(select, (n,), prepare=True, binary=n == 9).fetchall() == expected[:n]
        print("all boolean triples, null extension, rebind, generic and custom plans passed")
        array_q = f"""select s.id,
                            d.id = any ('{{2,null}}'::int[]),
                            d.id = any ('{{1,3,5}}'::int[]),
                            d.id = any ('{{}}'::int[]),
                            d.id = any ('{{null}}'::int[]),
                            d.id::text = any ('{{xx,1,null}}'::text[]),
                            d.id::text = any ('[3:4]={{2,3}}'::text[]),
                            d.id = any ('{{{{1,2}},{{3,4}}}}'::int[]),
                            case when d.c then s.a else s.b end
                       from {source} s left join {dim} d on d.id = s.fk
                       order by s.id limit %s::bigint"""
        memberships = []
        for i, (a, b, c) in enumerate(product(values, repeat=3), 1):
            memberships.append(
                (
                    i,
                    True if c else None,
                    None if c is None else not c,
                    False,
                    None,
                    True if c is False else None,
                    c,
                    True if c is not None else None,
                    a if c else b,
                )
            )
        for n in (1, 27, 13, 27):
            assert db.execute(array_q, (n,), prepare=True, binary=n == 13).fetchall() == memberships[:n]
        one_dim = array_q.replace("d.id = any ('{{1,2},{3,4}}'::int[]),", "")
        assert one_dim != array_q
        for n in (8, 27):
            results = db.execute(one_dim, (n,), prepare=True, binary=n == 8).fetchall()
            assert results == [v[:-2] + v[-1:] for v in memberships[:n]]
        print("array equality with empty, multidimensional, shifted and null inputs passed")
        db.execute("set local time zone 'UTC'")
        scalar_q = f"""select s.id, d.id - s.id,
                            lower(d.id::text || 'AZ'), substr('abc', d.id),
                            round(5.125::numeric / d.id, 2),
                            case when d.id=1 then 123::numeric else 1::numeric / (d.id-1) end,
                            case when d.id=1 then 1 else 2147483647 - (d.id-1) end
                       from {source} s left join {dim} d on d.id = s.fk
                       order by s.id limit 27"""
        from decimal import Decimal

        for fmt in (True, False):
            for i, row in enumerate(db.execute(scalar_q, binary=fmt), 1):
                if i % 3 == 1:
                    expected_row = (i, None, None, None, None, None, None)
                elif i % 3 == 2:
                    expected_row = (i, 1 - i, "1az", "abc", Decimal("5.13"), 123, 1)
                else:
                    expected_row = (i, 2 - i, "2az", "bc", Decimal("2.56"), 1, 2147483646)
                assert row == expected_row
            assert i == 27
        db.execute(f"alter table {dim} add column at_time timestamptz")
        db.execute(f"update {dim} set at_time=timestamptz '2021-02-19 23:56:33+00' where id=2")
        dates = f"""select s.id, d.at_time::date, date_trunc('hours', d.at_time - timestamptz '2021-02-19 21:51+00'),
                         to_char(d.at_time, 'YYYY-MM-DD'), d.at_time < timestamptz '2022-01-01 00:00:00+00'
                    from {source} s left join {dim} d on d.id=s.fk
                    order by s.id limit 27"""
        import datetime

        for tz, day in [("UTC", 19), ("Asia/Tokyo", 20)]:
            db.execute(f"set local time zone '{tz}'")
            for i, row in enumerate(db.execute(dates, prepare=True), 1):
                if i % 3 == 0:
                    assert row == (
                        i,
                        datetime.date(2021, 2, day),
                        datetime.timedelta(hours=2),
                        f"2021-02-{day}",
                        True,
                    )
                else:
                    assert row == (i, None, None, None, None)
            assert i == 27
        print("integer, text, numeric, nullable date and timezone-dependent expressions passed")
        # Consume the limit only for an actual match. A repeated missing key
        # may hit the memo and still has to suppress the outer row.
        db.execute(
            f"update {source} set fk = case when id = 24 then 1 when id = 27 then 2 when id % 4 = 0 then null else 3 end"
        )
        inner = f"""select s.id, d.c from {source} s join {dim} d on d.id = s.fk
                    order by s.id limit %s::bigint"""
        chained = f"""select s.id, d.c, n.c from {source} s
                      join {dim} d on d.id = s.fk
                      left join {dim} n on n.id = s.id
                      order by s.id limit %s::bigint"""
        hits = [(24, False), (27, True)]
        for mode in ("force_custom_plan", "force_generic_plan"):
            db.execute(f"set local plan_cache_mode = {mode}")
            for limit in [1, 50, 0, 2, 1]:
                assert db.execute(inner, (limit,), prepare=True, binary=limit == 2).fetchall() == hits[:limit]
                assert db.execute(chained, (limit,), prepare=True).fetchall() == [
                    (i, c, False) for i, c in hits[:limit]
                ]
        print("inner joins, repeated misses, null driver, limit and mixed chain passed")
    finally:
        db.execute("rollback")


def check_arrays(db):
    tag = "logic_" + uuid4().hex
    source, dim = tag + "_s", tag + "_d"
    db.execute("begin")
    try:
        db.execute("set local statement_timeout = '10s'")
        for node in ("mergejoin", "hashjoin", "seqscan", "bitmapscan", "indexonlyscan"):
            db.execute(f"set local enable_{node} = off")
        db.execute(f"create table {source}(id int primary key, fk int, a bool, b bool)")
        db.execute(f"create table {dim}(id int primary key, c bool)")
        db.execute(f"insert into {dim} values (1,false),(2,true)")
        db.execute(f"insert into {dim} select i,false from generate_series(4,900)i")
        values = (None, False, True)
        expected = []
        with db.cursor() as cur:
            for i, (a, b, c) in enumerate(product(values, repeat=3), 1):
                fk = 3 if c is None else 1 + int(c)
                cur.execute(f"insert into {source} values (%s,%s,%s,%s)", (i, fk, a, b))
                expected.append(
                    (
                        i,
                        sql_and(a, b, c),
                        sql_or(a, b, c),
                        sql_and(sql_or(a, b), c),
                        None if c is None else not c,
                        next((x for x in (c, a, b) if x is not None), None),
                        sql_or(sql_and(a, b), c),
                    )
                )
        db.execute(f"analyze {source}")
        db.execute(f"analyze {dim}")
        db.execute("set local plan_cache_mode = force_custom_plan")
        from psycopg.types.numeric import Int8

        ids = [None if c is None else 1 + int(c) for a, b, c in product(values, repeat=3)]
        for term, ok in [
            ("d.id = any ('{2,null}'::int[])", lambda k: True if k == 2 else None),
            ("d.id = any ('{}'::int[])", lambda k: False),
            ("d.id = any ('[3:4]={1,2}'::int[])", lambda k: True if k is not None else None),
            ("d.id = any ('{{1,2},{3,4}}'::int[])", lambda k: True if k is not None else None),
            ("d.id::text = any ('{2,null}'::text[])", lambda k: True if k == 2 else None),
            ("d.id::text = any ('[3:4]={2,3}'::text[])", lambda k: k == 2 if k else None),
        ]:
            q = f"select s.id,d.id,{term} from {source} s left join {dim} d on d.id=s.fk order by s.id limit %s::bigint"
            for n in (8, 27):
                a = db.execute(q, (Int8(n),), binary=n == 8, prepare=True).fetchall()
                assert a == [(i, k, ok(k)) for i, k in enumerate(ids[:n], 1)]
        print("separate array membership checks passed")
    finally:
        db.execute("rollback")


if __name__ == "__main__":
    with psycopg.connect(autocommit=True) as db:
        check(db)
        check_arrays(db)
