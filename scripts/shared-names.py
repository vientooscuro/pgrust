"""A statement published by one session, then a change by another: a new session must read what one that never saw the statement does.

Each case runs its query under its own text three times, makes the change, and asks again in a new session, once by that text
and once by a text nobody published. The two answers, or their SQLSTATEs, are the same on PostgreSQL by its nature.
Then the change comes at worse moments of the publishing session: between its Parse and its Bind, in and out of a block, and
while its Parse waits for a lock of the changing transaction.
With SERVER_LOG naming the server's stderr (started with PGRUST_SHARED_STATEMENTS_LOG=1), the changes that move no answer
must also leave the text served: the new session's own count of store hits is read at its exit.
Connects by the PG* environment as a superuser; `python3 shared-names.py [case...]`.
"""
import os
import re
import sys
import threading
import time

import psycopg
from psycopg import pq

SETUP = """
drop schema if exists sn_a cascade; drop schema if exists sn_b cascade; drop schema if exists sn_c cascade; drop schema if exists sn_user cascade;
create schema sn_a; create schema sn_b; create schema sn_c;
do $$ begin create role sn_user; exception when duplicate_object then null; end $$;
do $$ begin create role sn_owner; exception when duplicate_object then null; end $$;
alter role sn_user nosuperuser nobypassrls; grant usage, create on schema sn_a, sn_b to sn_user, sn_owner;
create table sn_b.t(id int, v text, last_value int, n numeric);
insert into sn_b.t select g, 'b' || g, 7, g / 2.0 from generate_series(1, 5) g;
create table sn_b.s(k int); insert into sn_b.s values (1); create table sn_c.t as select 1 as id, 'c' as v;
create type sn_b.mood as enum ('sad', 'ok'); create domain sn_b.small as int check (value < 100);
create function sn_b.f(x bigint) returns text language sql stable as $$ select 'bigint' $$;
create function sn_b.inl(x int) returns int language sql immutable as $$ select x + 1 $$;
create function sn_b.lt(a text, b text) returns bool language sql immutable as $$ select a = b $$;
create operator sn_b.=== (leftarg = text, rightarg = text, function = sn_b.lt);
create view sn_b.w as select id, v from sn_b.t where id < 4;
create table sn_b.p(id int, v text) partition by range (id); create table sn_b.p1 partition of sn_b.p for values from (0) to (10);
create table sn_b.p2(id int, v text); insert into sn_b.p values (1, 'p1'); insert into sn_b.p2 values (11, 'p2');
alter table sn_b.t owner to sn_owner; alter view sn_b.w owner to sn_owner;
grant select on all tables in schema sn_b to sn_user; analyze sn_b.t;
"""
T = "select * from t where id = %s"
P = "select * from p where id = %s"
USER_PATH = '"$user", sn_b'
# name: (query, its arguments, the change, the role that asks[, its search path[, the role that asks after]])
CASES = {
    "nothing": (T, (1,), "select 1", None),
    "a table nobody reads": (T, (1,), "create table sn_b.unread(id int)", None),
    "a table in front": (T, (1,), "create table sn_a.t as select 1 as id, 'a' as v", None),
    "a view in front": (T, (1,), "create view sn_a.t as select 1 as id, 'view' as v", None),
    "a matview in front": (T, (1,), "create materialized view sn_a.t as select 1 as id, 'mat' as v", None),
    "a sequence in front": ("select last_value from t limit %s", (1,), "create sequence sn_a.t start 42", None),
    "a table in front and gone": (T, (1,), "create table sn_a.t(id int); drop table sn_a.t", None),
    "a renamed table in front": (T, (1,), "create table sn_a.q as select 1 as id, 'q' as v; alter table sn_a.q rename to t", None),
    "a table moved in front": (T, (1,), "create table sn_b.q as select 1 as id, 'q' as v; alter table sn_b.q rename to u; alter table sn_b.u set schema sn_a; alter table sn_a.u rename to t", None),
    "a table brought in front": (T, (1,), "alter table sn_c.t set schema sn_a", None),
    "the front one taken away": (T, (1,), "alter table sn_c.t set schema sn_a; alter table sn_a.t set schema sn_c", None),
    "a table renamed away, another to its name": (T, (1,), "create table sn_b.q as select 1 as id, 'q' as v; alter table sn_b.t rename to old; alter table sn_b.q rename to t", None),
    "a table dropped and made in front": (T, (1,), "create table sn_a.t(id int); drop table sn_a.t; create table sn_a.t as select 1 as id, 'again' as v", None),
    "the user's own schema": (T, (1,), "create schema sn_user authorization sn_user; create table sn_user.t as select 1 as id, 'mine' as v; grant select on sn_user.t to sn_user", "sn_user", USER_PATH),
    "another role's own schema": (T, (1,), "create schema sn_user; grant usage on schema sn_user to public; create table sn_user.t as select 1 as id, 'mine' as v; grant select on sn_user.t to public", "sn_owner", USER_PATH, "sn_user"),
    "another role": (T, (1,), "revoke select on sn_b.t from sn_user", "sn_owner", "sn_a, sn_b", "sn_user"),
    "a name that was the outer query's": ("select id from t where id = %s and exists (select 1 from s where v = 'b1')", (1,), "alter table sn_b.s add v text default 'inner'", None),
    "a type in front": ("select 'ok'::mood::text, %s::int", (1,), "create type sn_a.mood as enum ('sad')", None),
    "a domain in front": ("select 50::small, %s::int", (1,), "create domain sn_a.small as int check (value < 10)", None),
    "a function in front": ("select f(%s::bigint)", (1,), "create function sn_a.f(x bigint) returns text language sql as $$ select 'front' $$", None),
    "a better overload behind": ("select f(%s::int)", (1,), "create function sn_b.f(x int) returns text language sql as $$ select 'int' $$", None),
    "a better overload in front": ("select f(%s::int)", (1,), "create function sn_a.f(x int) returns text language sql as $$ select 'front int' $$", None),
    "a worse overload in front": ("select f(%s::int)", (1,), "create function sn_a.f(x numeric) returns text language sql as $$ select 'front numeric' $$", None),
    "a function replaced": ("select inl(%s::int)", (1,), "create or replace function sn_b.inl(x int) returns int language sql immutable as $$ select x + 100 $$", None),
    "a function dropped": ("select inl(%s::int)", (1,), "drop function sn_b.inl(int)", None),
    "an operator in front": ("select 'a'::text === 'b'::text, %s::int", (1,), "create function sn_a.ne(a text, b text) returns bool language sql immutable as $$ select a <> b $$; create operator sn_a.=== (leftarg = text, rightarg = text, function = sn_a.ne)", None),
    "a cast": ("select id::text::sn_b.mood from t where id = %s", (9,), "create cast (text as sn_b.mood) with inout as implicit", None),
    "an enum's label": ("select 'fine'::mood::text, %s::int", (1,), "alter type sn_b.mood add value 'fine'", None),
    "an enum's rename": ("select 'ok'::mood::text, %s::int", (1,), "alter type sn_b.mood rename value 'ok' to 'good'", None),
    "a domain's check": ("select %s::int::small", (50,), "alter domain sn_b.small add constraint c2 check (value < 20)", None),
    "a domain's check dropped": ("select %s::int::small", (150,), "alter domain sn_b.small drop constraint small_check", None),
    "a domain's not null": ("select nullif(%s::int, 1)::small", (1,), "alter domain sn_b.small set not null", None),
    "a column added": (T, (1,), "alter table sn_b.t add x int default 5", None),
    "a column's type": ("select v from t where n = %s", (1,), "alter table sn_b.t alter n type int", None),
    "a table recreated": (T, (1,), "drop view sn_b.w; drop table sn_b.t; create table sn_b.t as select 1 as id, 'new' as v", None),
    "a view replaced": ("select * from w where id = %s", (4,), "create or replace view sn_b.w as select id, v from sn_b.t where id < 5", None),
    "a partition attached": (P, (11,), "alter table sn_b.p attach partition sn_b.p2 for values from (10) to (20)", None),
    "a partition created": (P, (21,), "create table sn_b.p3 partition of sn_b.p for values from (20) to (30); insert into sn_b.p values (21, 'p3')", None),
    "a partition detached": (P, (1,), "alter table sn_b.p detach partition sn_b.p1", None),
    "a child created": (T, (1,), "create table sn_b.tc() inherits (sn_b.t); insert into sn_b.tc values (1, 'child')", None),
    "a table made a child": (T, (1,), "create table sn_b.tc(like sn_b.t); insert into sn_b.tc values (1, 'child'); alter table sn_b.tc inherit sn_b.t", None),
    "truncate": (T, (1,), "truncate sn_b.t", None),
    "analyze": (T, (1,), "insert into sn_b.t select g, 'x', 1, 1 from generate_series(1, 5000) g; analyze sn_b.t", None),
    "select revoked": (T, (1,), "revoke select on sn_b.t from sn_user", "sn_user"),
    "a column's select": ("select id from t where id = %s", (1,), "revoke select on sn_b.t from sn_user; grant select(id) on sn_b.t to sn_user", "sn_user"),
    "the schema's usage": (T, (1,), "revoke usage on schema sn_b from sn_user", "sn_user"),
    "the schema named": ("select * from sn_b.t where id = %s", (1,), "revoke usage on schema sn_b from sn_user", "sn_user"),
    "execute revoked": ("select inl(%s::int)", (1,), "revoke execute on function sn_b.inl(int) from public", "sn_user"),
    "a role made superuser": (T, (1,), "revoke select on sn_b.t from sn_user; alter role sn_user superuser", "sn_user"),
    "a role joined": (T, (1,), "revoke select on sn_b.t from sn_user; grant sn_owner to sn_user", "sn_user"),
    "row security": (T, (1,), "alter table sn_b.t enable row level security", "sn_user"),
    "row security with a policy": (T, (1,), "alter table sn_b.t enable row level security; create policy p on sn_b.t using (id > 1)", "sn_user"),
    "row security for the owner": (T, (1,), "alter table sn_b.t enable row level security; alter table sn_b.t force row level security", "sn_owner"),
    "a view's owner": ("select * from w where id = %s", (1,), "alter view sn_b.w owner to sn_user; revoke select on sn_b.t from sn_user", "sn_user"),
    "a view's invoker": ("select * from w where id = %s", (1,), "alter view sn_b.w set (security_invoker = true); revoke select on sn_b.t from sn_user", "sn_user"),
    "row security under a view": ("select * from w where id = %s", (1,), "alter view sn_b.w set (security_invoker = true); alter table sn_b.t enable row level security", "sn_user"),
}

SERVED = ("nothing", "a table nobody reads")  # the changes a published text outlives

# A database dropped and made again under its OID, from a template where `t` is the same relation: the change it has there.
REBORN = {
    "a database again, a column": ("alter table sn_b.t add x int default 5", None),
    "a database again, a column's type": ("alter table sn_b.t alter n type int", None),
    "a database again, row security": ("alter table sn_b.t enable row level security", "sn_user"),
}
REBORN_OID = 3000000001
RENAMED = "a database renamed"


def connect(role, path="sn_a, sn_b", **where):
    c = psycopg.connect(autocommit=True, **where)
    c.execute(f"set search_path = {path}")
    if role:
        c.execute(f"set session authorization {role}")
    return c


def answer(c, query, args):
    try:
        cur = c.execute(query, args, prepare=True)
        return [d.name for d in cur.description], cur.fetchall()
    except psycopg.Error as e:
        return e.sqlstate


def seen(role, path, query, args):
    """What a new session answers by the published text, and one that never saw it."""
    with connect(role, path) as after:
        got = answer(after, query, args)
    with connect(role, path) as fresh:
        return got, answer(fresh, query + " /* unseen */", args)


def exits():
    """The `source_hits` of each session gone so far, by the server's log."""
    with open(os.environ["SERVER_LOG"], errors="replace") as f:
        return [int(n) for n in re.findall(r"shared statements: source_hits=(\d+)", f.read())]


def settled():
    """`exits`, once no session's line is on its way."""
    was, now = None, exits()
    while was != now:
        time.sleep(0.5)
        was, now = now, exits()
    return now


def served(role, path, query, args):
    """Whether the store served the published text to the next session: asked first after the change, for whoever misses publishes."""
    before = settled()
    with connect(role, path) as after:
        answer(after, query, args)
    new = settled()[len(before):]
    return len(new) == 1 and new[0] > 0


def parsed_before(c, admin, query, args, change, when):
    """`c` publishes the query with the change made after its Parse, or while that waits (`when` "during")."""
    text = query
    for n in range(len(args)):
        text = text.replace("%s", f"${n + 1}", 1)
    values = [str(a).encode() for a in args]
    if when == "during":
        locker = psycopg.connect()
        locker.execute("lock table sn_b.t in access exclusive mode")
        waiting = threading.Thread(target=lambda: c.pgconn.prepare(b"p", text.encode()))
        waiting.start()
        time.sleep(0.15)
        locker.execute(change)
        locker.commit()
        locker.close()
        waiting.join()
    else:
        c.pgconn.exec_(b"begin" if when == "in a block" else b"select 1")
        c.pgconn.prepare(b"p", text.encode())
        try:
            admin.execute("set lock_timeout = '300ms'")
            admin.execute(change)
        except psycopg.errors.LockNotAvailable:
            c.pgconn.exec_(b"rollback")  # the block's Parse locked what the change is of: it cannot come here
            return None, None
        finally:
            admin.execute("reset lock_timeout")
    for _ in range(3):
        c.pgconn.exec_prepared(b"p", values)
    if when == "in a block":
        c.pgconn.exec_(b"commit")
    return text, values


def raw(role, path, text, values):
    with connect(role, path) as c:
        res = c.pgconn.exec_params(text.encode(), values)
        if res.status != pq.ExecStatus.TUPLES_OK:
            return res.error_field(pq.DiagnosticField.SQLSTATE).decode()
        return [[res.get_value(i, j) for j in range(res.nfields)] for i in range(res.ntuples)]


def reborn(admin, change, role):
    """What a new session answers in the database made again by the text published in the first one, and by a new text."""
    names = ("sn_db", "sn_v1", "sn_v2")
    for db in names:
        admin.execute(f"drop database if exists {db}")
    try:
        admin.execute("create database sn_v1")
        with connect(None, dbname="sn_v1") as c:
            c.execute(SETUP)
        admin.execute("create database sn_v2 template sn_v1")
        with connect(None, dbname="sn_v2") as c:
            c.execute(change)
        admin.execute(f"create database sn_db template sn_v1 oid {REBORN_OID}")
        with connect(role, dbname="sn_db") as c:
            was = [answer(c, T, (1,)) for _ in range(3)]
        admin.execute("drop database sn_db")
        admin.execute(f"create database sn_db template sn_v2 oid {REBORN_OID}")
        with connect(role, dbname="sn_db") as after, connect(role, dbname="sn_db") as fresh:
            return was[0], answer(after, T, (1,)), answer(fresh, T + " /* unseen */", (1,))
    finally:
        for db in names:
            admin.execute(f"drop database if exists {db}")


def renamed(admin):
    """Two databases of one origin trade a name: what new sessions answer in each by the texts published before, and by new ones."""
    names = ("sn_db", "sn_v1", "sn_v2")
    texts = (T, "select current_database()::text, id from t where id = %s")
    for db in names:
        admin.execute(f"drop database if exists {db}")
    try:
        admin.execute("create database sn_v1")
        with connect(None, dbname="sn_v1") as c:
            c.execute(SETUP)
        admin.execute("create database sn_v2 template sn_v1")
        with connect(None, dbname="sn_v2") as c:
            c.execute("alter table sn_b.t add x int default 5")
        with connect(None, dbname="sn_v1") as c:
            was = [[answer(c, t, (1,)) for t in texts] for _ in range(3)][0]
        admin.execute("alter database sn_v1 rename to sn_db")
        admin.execute("alter database sn_v2 rename to sn_v1")
        got, want = [], []
        for db in ("sn_v1", "sn_db"):
            with connect(None, dbname=db) as after, connect(None, dbname=db) as fresh:
                got.append([answer(after, t, (1,)) for t in texts])
                want.append([answer(fresh, t + " /* unseen */", (1,)) for t in texts])
        return was, got, want
    finally:
        for db in names:
            admin.execute(f"drop database if exists {db}")


def main():
    names = [n for n in sys.argv[1:] or CASES if n in CASES]
    admin = psycopg.connect(autocommit=True)
    bad = 0
    for name in names:
        query, args, change, role, path, role_after = (*CASES[name], "sn_a, sn_b", CASES[name][3])[:6] if len(CASES[name]) == 4 else (*CASES[name], CASES[name][3])[:6]
        admin.execute(SETUP)
        admin.execute("revoke sn_owner from sn_user")
        with connect(role, path) as before:
            was = [answer(before, query, args) for _ in range(3)]
        # one session has the statement open across the change: its next run reads what a new one does
        with connect(role, path) as open_session:
            answer(open_session, query, args)
            admin.execute(change)
            hit = name not in SERVED or "SERVER_LOG" not in os.environ or served(role_after, path, query, args)
            got, want = seen(role_after, path, query, args)
        ok = got == want and all(w == was[0] for w in was)
        bad += not ok or not hit
        if not hit:
            print(name, "WRONG: the published text was not served from the store", flush=True)
        print(name, "ok" if ok else f"WRONG: {got}, a session that never saw it: {want}; before: {was[0]}", flush=True)
        for when in ("after Parse", "in a block", "during"):
            if when == "during" and " t " not in query + " ":
                continue
            admin.execute(SETUP)
            admin.execute("revoke sn_owner from sn_user")
            with connect(role, path) as c:
                text, values = parsed_before(c, admin, query, args, change, when)
                if text is None:
                    continue
                got, want = raw(role_after, path, text, values), raw(role_after, path, text + " /* unseen */", values)
            if got != want:
                bad += 1
                print(name, when, f"WRONG: {got}, a session that never saw it: {want}", flush=True)
    for name in [n for n in sys.argv[1:] or REBORN if n in REBORN]:
        admin.execute(SETUP)
        was, got, want = reborn(admin, *REBORN[name])
        # The change shows: an old answer is not a right one by chance.
        ok = got == want != was
        bad += not ok
        print(name, "ok" if ok else f"WRONG: {got}, a session that never saw it: {want}; before: {was}", flush=True)
    if not sys.argv[1:] or RENAMED in sys.argv[1:]:
        was, got, want = renamed(admin)
        # Both show: the other database's column under the old name, the same database's new name.
        ok = got == want and got[0][0] != was[0] and got[1][0] == was[0] and got[1][1] != was[1]
        bad += not ok
        print(RENAMED, "ok" if ok else f"WRONG: {got}, sessions that never saw it: {want}; before: {was}", flush=True)
    if "SERVER_LOG" not in os.environ:
        print("whether the store served a text: not checked, no SERVER_LOG", flush=True)
    # A table only its session sees moves nobody's answers, its own session's alone.
    if not sys.argv[1:]:
        admin.execute(SETUP)
        with connect(None) as one, connect(None) as other:
            was = answer(one, T, (1,))
            other.execute("create temp table t as select 1 as id, 'temp' as v")
            ok = answer(other, T, (1,))[1] == [(1, "temp")] and answer(one, T, (1,)) == was
            with connect(None) as new:
                ok = ok and answer(new, T, (1,)) == was
        print("a temporary table", "ok" if ok else "WRONG", flush=True)
        bad += not ok
    admin.execute("drop schema if exists sn_user cascade; drop schema sn_a, sn_b, sn_c cascade; drop role sn_user; drop role sn_owner")
    sys.exit(bad != 0)


main()
