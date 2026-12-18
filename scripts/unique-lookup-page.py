"""Bounded unique lookups on ordinary relations. Use a disposable database."""
import uuid

import psycopg


def check(db):
    prefix = "point_" + uuid.uuid4().hex
    source, lookup, label = (prefix + x for x in ("_s", "_i", "_l"))
    db.execute("begin")
    try:
        db.execute("set local statement_timeout = '10s'")
        db.execute("set local enable_mergejoin = off")
        db.execute("set local enable_hashjoin = off")
        db.execute("set local enable_bitmapscan = off")
        db.execute("set local enable_seqscan = off")
        db.execute("set local enable_indexonlyscan = off")
        db.execute(f"create table {source}(id int primary key, ref int, body text)")
        db.execute(f"create table {lookup}(id int primary key, dropped text, name text, ref int)")
        db.execute(f"create table {label}(id int primary key, txt text)")
        db.execute(f"alter table {lookup} drop column dropped")
        db.execute(f"alter table {label} alter column txt set storage external")
        db.execute(f"""insert into {source}
                     select i, case when i%9<>0 then (i/3)%5 end,
                               case when i%11<>0 then 'row' || i::text end
                     from generate_series(1,120) as t(i)""")
        db.execute(f"""insert into {lookup}
                       values (0,null,1), (1,'x',2), (2,'',null), (3,'ý',3)""")
        db.execute(f"""insert into {label} values (1,repeat('Яz',5200)),(3,null)""")
        # The optimizer can replace a parameterized probe with a full
        # inner walk and a join filter on a one-page fixture.
        db.execute(f"insert into {lookup} select i, 'filler', null from generate_series(101,2100) t(i)")
        db.execute(f"insert into {label} select i, 'filler' from generate_series(101,2100) t(i)")
        for t in (source, lookup, label):
            db.execute(f"analyze {t}")

        query = f"""select a.id, b.id, c.id, a.body, c.txt, b.name, c.txt,
                       case when b.id is not null then
                           coalesce(b.name, '-') || case when c.txt is null then ''
                                                        else '/' || c.txt end end as tag,
                       case when c.id is null then 'absent' else c.txt end as short_tag,
                       case when b.id is not null then
                           case when b.name = 'x' then 'first'
                                when b.name like 'ý%%' and b.id = 3 then 'third'
                                when b.name is null and c.txt is not null then 'fallback'
                                else b.name || ':' end end as kind,
                       b.name = 'x' and c.id = 3, b.name = 'x' or c.id = 3,
                       c.id <> 3 and b.name <> 'x', c.id <> 3 or b.name <> 'x'
                   from {source} a left join {lookup} b on a.ref = b.id
                                   left join {label} c on c.id = b.ref"""
        page = query + " order by a.id desc limit %s::bigint"
        point = query + " where a.id = %s::int limit %s::bigint"

        def expected(n):
            fk = (n//3) % 5 if n % 9 else None
            title = "row" + str(n) if n % 11 else None
            name, ref = {0: (None, 1), 1: ("x", 2), 2: ("", None),
                         3: ("ý", 3)}.get(fk, (None, None))
            bid = fk if fk in range(4) else None
            cid = ref if ref in (1, 3) else None
            text = 'Яz' * 5200 if cid == 1 else None
            tag = ((name if name is not None else "-") + ("/" + text if text else "")
                   if bid is not None else None)
            kind = {0: 'fallback', 1: 'first', 2: ':', 3: 'third'}.get(bid)
            x = None if name is None else name == 'x'
            y = None if cid is None else cid == 3
            both = False if False in (x, y) else (None if None in (x, y) else True)
            either = True if True in (x, y) else (None if None in (x, y) else False)
            return (n, bid, cid, title, text, name, text, tag, "absent" if cid is None else text,
                    kind, both, either, None if either is None else not either,
                    None if both is None else not both)

        plan = db.execute("explain (format json) " + page, (50,)).fetchone()[0][0]["Plan"]
        assert plan["Node Type"] == "Limit"
        for _ in range(2):
            plan = plan["Plans"][0]
            assert plan["Node Type"] == "Nested Loop" and plan["Inner Unique"]
            assert plan["Join Type"] == "Left" and "Join Filter" not in plan
            inner = plan["Plans"][1]
            if inner["Node Type"] == "Memoize":
                inner = inner["Plans"][0]
            assert inner["Node Type"] == "Index Scan" and "Index Cond" in inner
        assert plan["Plans"][0]["Node Type"] == "Index Scan"

        for mode in ("force_custom_plan", "force_generic_plan"):
            db.execute("set local plan_cache_mode = " + mode)
            for binary in (False, True):
                for n in (1, 50, 64, 0, 71, 2):
                    rows = db.execute(page, (n,), binary=binary, prepare=True).fetchall()
                    assert rows == [expected(i) for i in range(120, 120-n, -1)], (n, binary, mode)
                for n in (1, 2, 4, 7, 9, 10, 13, 121, None):
                    rows = db.execute(point, (n, 50), binary=binary, prepare=True).fetchall()
                    assert rows == ([expected(n)] if n and n <= 120 else []), (n, binary, mode)
        db.execute("set local plan_cache_mode = force_custom_plan")
        # Compare the typed direct projection with ordinary SQL values.
        # date_part may return NULL even when both of its arguments are set.
        db.execute("set local time zone 'Europe/Berlin'")
        db.execute(f"alter table {source} add column moment timestamptz, add column dt date")
        db.execute(f"""update {source}
                    set moment = case when id = 1 then 'infinity'::timestamptz
                                      when id = 2 then '2024-03-31 01:05:00+00'::timestamptz end,
                        dt = case when id = 1 then '-infinity'::date
                                  when id = 2 then '2024-03-31'::date end""")
        dates = f"""select a.id, b.name, a.ref::text,
                case when date_part('hour', a.moment) < 10::double precision
                     then '0' || date_part('hour', a.moment)::text
                     else date_part('hour', a.moment)::text end,
                date_part('month', a.dt)::text, date_part('hour', a.moment)
              from {source} a left join {lookup} b on b.id=a.ref
              order by a.id limit %s::bigint"""
        for binary in (False, True):
            rows = db.execute(dates, (3,), binary=binary, prepare=True).fetchall()
            assert rows == [(1, None, '0', None, None, None), (2, None, '0', '03', '3', 3.0),
                            (3, 'x', '1', None, None, None)]
        db.execute("set local time zone 'UTC'")
        assert db.execute(dates, (2,), prepare=True).fetchall()[-1][3:] == ('01', '3', 1.0)
        # A small sequential driver with a residual equality.
        db.execute("set local enable_seqscan = on")
        db.execute("set local plan_cache_mode = force_custom_plan")
        db.execute("set local random_page_cost = 10")
        rows = db.execute(point, (4, 12), binary=True, prepare=False).fetchall()
        assert rows == [expected(4)]
        # A later predicate cannot be skipped, and offset must still count input rows.
        assert db.execute(query + " where b.name is null order by a.id desc limit 3 offset 1",
                          (), prepare=True).fetchall() == [
            r for r in map(expected, range(120, 0, -1)) if r[5] is None][1:4]
        db.execute("savepoint changed")
        db.execute(f"update {lookup} set name='new' where id=1")
        assert db.execute(point, (4, 1), prepare=True).fetchone()[5] == "new"
        db.execute(f"alter table {lookup} drop constraint {lookup}_pkey")
        db.execute(f"insert into {lookup} values (1,'second',null)")
        assert sorted(row[5] for row in db.execute(point, (4, 2), prepare=True)) == ["new", "second"]
        db.execute("rollback to changed")
        assert db.execute(point, (4, 4), prepare=True).fetchall() == [expected(4)]
        # Seq Scan join filters read through the table AM, using the
        # primary key under the current locks, including after a replan.
        db.execute("set local enable_indexscan = off")
        db.execute("set local enable_material = off")
        db.execute("set local enable_memoize = off")
        db.execute(f"create table {prefix}_small(id int primary key, ref int)")
        db.execute(f"create table {prefix}_keys(id int primary key, data text)")
        db.execute(f"insert into {prefix}_small values (1,2),(2,3),(3,1),(4,2),(5,null),(6,3)")
        db.execute(f"insert into {prefix}_keys values (1,null), (2,'x')")
        db.execute(f"analyze {prefix}_small")
        db.execute(f"analyze {prefix}_keys")
        direct = f"""select a.id, b.id, b.data from {prefix}_small a
                     left join {prefix}_keys b on b.id = a.ref"""
        whole = direct + " limit %s::bigint"
        by_id = direct + " where a.id = %s::int limit 1"
        seq = db.execute("explain (format json) " + whole, (12,)).fetchone()[0][0]["Plan"]
        nest = seq["Plans"][0]
        assert seq["Node Type"] == "Limit" and nest["Node Type"] == "Nested Loop"
        assert nest["Inner Unique"] and "Join Filter" in nest
        assert [p["Node Type"] for p in nest["Plans"]] == ["Seq Scan"] * 2
        want = [(1, 2, 'x'), (2, None, None), (3, 1, None), (4, 2, 'x'), (5, None, None), (6, None, None)]
        for mode in ("force_custom_plan", "force_generic_plan"):
            db.execute("set local plan_cache_mode = " + mode)
            assert sorted(db.execute(whole, (12,), prepare=True)) == want
            for k in (4, 2, 1, 5, 7):
                assert db.execute(by_id, (k,), prepare=True, binary=True).fetchall() == want[k-1:k]
        db.execute(f"alter table {prefix}_keys drop constraint {prefix}_keys_pkey")
        db.execute(f"insert into {prefix}_keys values (2,'twice')")
        assert sorted(db.execute(whole, (12,), prepare=True)) == sorted(want + [(1, 2, 'twice'), (4, 2, 'twice')])
    finally:
        db.execute("rollback")


if __name__ == "__main__":
    with psycopg.connect(autocommit=True) as conn:
        check(conn)
    print("Bounded lookup portal checks passed")
