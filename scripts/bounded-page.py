"""Check parameterized pages, explicit int4 order and index locks on a disposable database."""

import datetime
from uuid import uuid4

import psycopg
from psycopg.types.numeric import Int4, Int8


def check_parameters(c):
    tag = "bounded_" + uuid4().hex
    table = tag + "_a"
    c.execute("begin")
    try:
        c.execute("set local statement_timeout = '10s'")
        c.execute("set local max_parallel_workers_per_gather = 0")
        c.execute(f"create table {table}(k int primary key, title text, d date, enabled boolean, c int)")
        c.execute(f"""insert into {table}
                  select i,case when i%4=0 then null else 's'||i::text end,
                        date '2022-02-01'+i,i%3=0,3-i
                    from generate_series(1,41) t(i)""")
        c.execute(f"analyze {table}")
        fields = "s.k as pk, s.k as copy, s.title, s.d, s.enabled"
        seek = f"select {fields} from {table} s where s.k=%s::int limit %s::bigint"
        page = f"select {fields} from {table} s order by s.k limit %s::bigint"

        def value(i):
            return (
                i,
                i,
                "s" + str(i) if i % 4 else None,
                datetime.date(2022, 2, 1) + datetime.timedelta(i),
                i % 3 == 0,
            )

        def typed(args):
            return tuple(
                None if a is None else Int8(a) if i == len(args) - 1 else Int4(a) for i, a in enumerate(args)
            )

        def run(q, args, expected, fmt=False, description=True):
            r = c.execute(q, typed(args), prepare=True, binary=fmt)
            if description:
                assert [x.name for x in r.description] == ["pk", "copy", "title", "d", "enabled"]
                assert [x.type_code for x in r.description] == [23, 23, 25, 1082, 16]
            assert r.fetchall() == expected

        for m in ("force_custom_plan", "force_generic_plan", "auto"):
            c.execute("set local plan_cache_mode = " + m)
            for n in [None, 1, 50, 4, 0, 64, 65, 100000000, 3, 1]:
                run(page, (n,), [value(i) for i in range(1, 42)][:n], fmt=n in (1, 64))
                for k in (1, 4, 41, 75, None):
                    run(seek, (k, n), [value(k)] if k in (1, 4, 41) and n != 0 else [], fmt=n in (4, 50))
                run("select true as ok limit %s::bigint", (n,), [(True,)] if n != 0 else [], description=False)
            for q, args in [
                (page, (-1,)),
                (
                    seek,
                    (
                        1,
                        -1,
                    ),
                ),
                ("select false limit %s::bigint", (-1,)),
            ]:
                c.execute("savepoint badlimit")
                try:
                    c.execute(q, typed(args), prepare=True).fetchall()
                except psycopg.Error as ex:
                    assert ex.sqlstate == "2201W", ex.sqlstate
                    c.execute("rollback to badlimit")
                else:
                    raise AssertionError("negative limit was accepted")
        print("positive, null, large, zero, negative, missing, rebind, formats, descriptors passed")
        c.execute("set local plan_cache_mode = force_custom_plan")
        run(page.replace("s.k limit", "s.k desc limit"), (3,), [value(i) for i in (41, 40, 39)])
        run(page.replace("s.k limit", "s.c limit"), (3,), [value(i) for i in (41, 40, 39)])
        run(page + " offset 2", (2,), [value(3), value(4)])
        run(page.replace("order by", "where not enabled and k>5 order by"), (2,), [value(7), value(8)])
        run(f"select k from {table} where k>%s order by k limit %s::bigint", (40, 50), [(41,)], description=False)
        c.execute("set local enable_indexscan = off")
        run(page, (2,), [value(1), value(2)])
        c.execute("set local enable_indexscan = on")
        c.execute("set local enable_seqscan = off")
        run(seek, (2, 2), [value(2)])
        c.execute("set local enable_seqscan = on")
        c.execute(f"alter table {table} drop constraint {table}_pkey")
        c.execute(f"create index on {table} (k desc) where k>9")
        run(page, (2,), [value(1), value(2)])
        c.execute(f"alter table {table} add primary key(k)")
        run(page, (5,), [value(i) for i in range(1, 6)])
        print("ordering, offset, quals, disabled paths and index replacement passed")
        c.execute(f"create table {tag}_child() inherits ({table})")
        c.execute(f"insert into {tag}_child values (0,'s0',date '2022-02-01',true,0)")
        run(page, (1,), [(0, 0, "s0", datetime.date(2022, 2, 1), True)])
        run(page.replace("from ", "from only "), (1,), [value(1)])
        print("inheritance passed")
        c.execute(f"drop table {tag}_child")
        c.execute(f"alter table {table} enable row level security")
        c.execute(f"alter table {table} force row level security")
        c.execute(f"create policy filter_visible on {table} for select using (k>30)")
        if not c.execute("select rolsuper or rolbypassrls from pg_roles where rolname=current_user").fetchone()[0]:
            run(page, (2,), [value(31), value(32)])
            run(seek, (2, 2), [])
            print("forced row policy passed")
        c.execute(f"alter table {table} disable row level security")
        run(page, (1,), [value(1)])
    finally:
        c.execute("rollback")


def check_order(c):
    t = "ord_" + uuid4().hex
    c.execute("begin")
    try:
        c.execute("set local statement_timeout='8s'")
        c.execute(f"create table {t}(word text,oldcol int,k int primary key,g int, payload bytea)")
        c.execute(f"alter table {t} drop column oldcol")
        keys = [0, -3, 5, -9, 2147483647, -2147483648, 99, 17, -11, 10, 9, 1]
        data = [
            (
                None if i == 0 else "Ж" * 3300 if i == 99 else str(i),
                i,
                None if i in (1, 9) else i % 4,
                bytes([i % 251]) * 3,
            )
            for i in keys
        ]
        with c.cursor() as cur:
            cur.executemany(f"insert into {t} values (%s,%s,%s,%s)", data)
        c.execute(f"analyze {t}")

        def page(mode, rev, n, fmt):
            order = "desc" if rev else "asc"
            a = c.execute(
                f"select word,k as id,g,payload,k as k2 from {t} order by k {order} limit %s::bigint",
                (Int8(n),),
                prepare=mode,
                binary=fmt,
            )
            assert [f.name for f in a.description] == ["word", "id", "g", "payload", "k2"]
            assert [f.type_code for f in a.description] == [25, 23, 23, 17, 23]
            rows = a.fetchall()
            target = sorted(data, key=lambda x: x[1], reverse=rev)[:n]
            assert len(rows) == len(target)
            assert all(r[:-1] == v and r[-1] == v[1] for r, v in zip(rows, target)), (rev, n, fmt)

        c.execute("set local plan_cache_mode=force_custom_plan")
        for n in (0, 1, 6, 10, 50, 64, 65):
            for rev in (False, True):
                for fmt in (0, 1):
                    page(False, rev, n, fmt)
        c.execute("set local enable_indexscan=off")
        for rev in ("asc", "desc"):
            for nulls in ("first", "last"):
                a = c.execute(
                    f"select g,k from {t} order by g {rev} nulls {nulls} limit %s::bigint",
                    (Int8(14),),
                    prepare=False,
                ).fetchall()
                expected = sorted((v[2] for v in data if v[2] is not None), reverse=rev == "desc")
                z = [None] * (len(data) - len(expected))
                assert [r[0] for r in a] == (z + expected if nulls == "first" else expected + z)
                assert sorted(x[1] for x in a) == sorted(keys)
        c.execute("set local enable_indexscan=on")
        for v in ("off", "on"):
            c.execute("set local enable_sort=" + v)
            page(False, False, 10, False)
        c.execute("set local plan_cache_mode=force_generic_plan")
        page(True, True, 12, True)
        c.execute(f"insert into {t}(word,k) select repeat('a',160),i from generate_series(1000,1999)i")
        data.extend([("a" * 160, i, None, None) for i in range(1000, 2000)])
        assert c.execute(f"select pg_relation_size('{t}')").fetchone()[0] > 16384
        page(True, True, 6, False)
        page(True, True, 50, True)
        c.execute(f"truncate {t}")
        data.clear()
        page(True, True, 50, False)
        print("ordered pages correct after growth, truncate, rebind, null placement, wide text and boundary keys")
    finally:
        c.execute("rollback")


def check_locks(db):
    t = "locks_" + uuid4().hex
    db.execute("begin")
    try:
        db.execute("set local lock_timeout = '2s'")
        db.execute("set local statement_timeout = '8s'")
        db.execute("set local plan_cache_mode = force_custom_plan")
        db.execute(f"create table {t} (i int not null, k int not null, s text)")
        db.execute(f"create index {t}_early on {t} (k) where i>0")
        db.execute(f"alter table {t} add primary key(i)")
        db.execute(f"create index {t}_late on {t} ((length(s)))")
        db.execute(f"insert into {t} values (-2,9,'a'),(2,5,'c'),(3,1,'z'),(-1,11,null)")
        db.execute(f"analyze {t}")

        def page(col, expected):
            out = db.execute(f"select i,s,k from {t} order by {col} limit %s::bigint", (Int8(50),), prepare=False)
            assert [x[0] for x in out.fetchall()] == expected

        by_i = [-2, -1, 2, 3]
        by_k = [3, 2, -2, -1]
        page("i", by_i)

        def read():
            q = f"select k,i from {t} where i=%s::integer limit %s::bigint"
            assert db.execute(q, (Int4(3), Int8(50)), prepare=False).fetchall() == [(1, 3)]

        read()
        locks = db.execute(f"""select count(distinct x.relation) from pg_locks x join pg_index i
                             on i.indexrelid=x.relation where x.pid=pg_backend_pid() and x.granted
                             and x.mode='AccessShareLock' and i.indrelid='{t}'::regclass""").fetchone()[0]
        assert locks == 3, ("index locks", locks)
        db.execute("savepoint a")
        db.execute(f"alter table {t} drop constraint {t}_pkey")
        db.execute(f"alter table {t} add primary key(k)")
        db.execute(f"drop index {t}_early")
        db.execute(f"create unique index {t}_re on {t}(i desc)")
        db.execute(f"analyze {t}")
        page("k", by_k)
        page("i", by_i)
        read()
        db.execute("rollback to savepoint a")
        page("k", by_k)
        page("i", by_i)
        read()
        db.execute(f"alter table {t} drop constraint {t}_pkey")
        db.execute(f"alter table {t} add primary key(i) deferrable initially deferred")
        db.execute(f"insert into {t} values(3,2,'zz')")
        out = db.execute(f"select i from {t} where i=%s limit %s", (Int4(3), Int8(50)), prepare=False)
        assert out.fetchall() == [(3,), (3,)]
        print("secondary locks, key replacement, rollback, deferred duplicate passed")
    finally:
        db.execute("rollback")


if __name__ == "__main__":
    with psycopg.connect(autocommit=True) as db:
        check_parameters(db)
        check_order(db)
        check_locks(db)
