"""A statement published by one session, then a change by another: a new session must read what one that never saw the statement does.

Each case runs its query under its own text three times, makes the change, and asks again in a new session, once by that text
and once by a text nobody published. The two answers, or their SQLSTATEs, are the same on PostgreSQL by its nature.
Connects by the PG* environment as a superuser; `python3 shared-names.py [case...]`.
"""
import sys

import psycopg

SETUP = """
drop schema if exists sn_a cascade; drop schema if exists sn_b cascade;
create schema sn_a; create schema sn_b;
do $$ begin create role sn_user; exception when duplicate_object then null; end $$;
do $$ begin create role sn_owner; exception when duplicate_object then null; end $$;
alter role sn_user nosuperuser nobypassrls; grant usage, create on schema sn_a, sn_b to sn_user, sn_owner;
create table sn_b.t(id int, v text, last_value int, n numeric);
insert into sn_b.t select g, 'b' || g, 7, g / 2.0 from generate_series(1, 5) g;
create type sn_b.mood as enum ('sad', 'ok'); create domain sn_b.small as int check (value < 100);
create function sn_b.f(x bigint) returns text language sql stable as $$ select 'bigint' $$;
create function sn_b.inl(x int) returns int language sql immutable as $$ select x + 1 $$;
create function sn_b.lt(a text, b text) returns bool language sql immutable as $$ select a = b $$;
create operator sn_b.=== (leftarg = text, rightarg = text, function = sn_b.lt);
create view sn_b.w as select id, v from sn_b.t where id < 4;
alter table sn_b.t owner to sn_owner; alter view sn_b.w owner to sn_owner;
grant select on all tables in schema sn_b to sn_user; analyze sn_b.t;
"""
T = "select * from t where id = %s"
# name: (query, its arguments, the change, the role that asks)
CASES = {
    "nothing": (T, (1,), "select 1", None),
    "a table in front": (T, (1,), "create table sn_a.t as select 1 as id, 'a' as v", None),
    "a view in front": (T, (1,), "create view sn_a.t as select 1 as id, 'view' as v", None),
    "a matview in front": (T, (1,), "create materialized view sn_a.t as select 1 as id, 'mat' as v", None),
    "a sequence in front": ("select last_value from t limit %s", (1,), "create sequence sn_a.t start 42", None),
    "a table in front and gone": (T, (1,), "create table sn_a.t(id int); drop table sn_a.t", None),
    "a renamed table in front": (T, (1,), "create table sn_a.q as select 1 as id, 'q' as v; alter table sn_a.q rename to t", None),
    "a table moved in front": (T, (1,), "create table sn_b.q as select 1 as id, 'q' as v; alter table sn_b.q rename to u; alter table sn_b.u set schema sn_a; alter table sn_a.u rename to t", None),
    "a type in front": ("select 'ok'::mood::text, %s::int", (1,), "create type sn_a.mood as enum ('sad')", None),
    "a domain in front": ("select 50::small, %s::int", (1,), "create domain sn_a.small as int check (value < 10)", None),
    "a function in front": ("select f(%s::bigint)", (1,), "create function sn_a.f(x bigint) returns text language sql as $$ select 'front' $$", None),
    "a better overload behind": ("select f(%s::int)", (1,), "create function sn_b.f(x int) returns text language sql as $$ select 'int' $$", None),
    "a function replaced": ("select inl(%s::int)", (1,), "create or replace function sn_b.inl(x int) returns int language sql immutable as $$ select x + 100 $$", None),
    "a function dropped": ("select inl(%s::int)", (1,), "drop function sn_b.inl(int)", None),
    "an operator in front": ("select 'a'::text === 'b'::text, %s::int", (1,), "create function sn_a.ne(a text, b text) returns bool language sql immutable as $$ select a <> b $$; create operator sn_a.=== (leftarg = text, rightarg = text, function = sn_a.ne)", None),
    "a cast": ("select id::text::sn_b.mood from t where id = %s", (9,), "create cast (text as sn_b.mood) with inout as implicit", None),
    "an enum's label": ("select 'fine'::mood::text, %s::int", (1,), "alter type sn_b.mood add value 'fine'", None),
    "an enum's rename": ("select 'ok'::mood::text, %s::int", (1,), "alter type sn_b.mood rename value 'ok' to 'good'", None),
    "a domain's check": ("select %s::int::small", (50,), "alter domain sn_b.small add constraint c2 check (value < 20)", None),
    "a column added": (T, (1,), "alter table sn_b.t add x int default 5", None),
    "a column's type": ("select v from t where n = %s", (1,), "alter table sn_b.t alter n type int", None),
    "a table recreated": (T, (1,), "drop view sn_b.w; drop table sn_b.t; create table sn_b.t as select 1 as id, 'new' as v", None),
    "a view replaced": ("select * from w where id = %s", (4,), "create or replace view sn_b.w as select id, v from sn_b.t where id < 5", None),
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


def connect(role):
    c = psycopg.connect(autocommit=True)
    c.execute("set search_path = sn_a, sn_b")
    if role:
        c.execute(f"set session authorization {role}")
    return c


def answer(c, query, args):
    try:
        cur = c.execute(query, args, prepare=True)
        return [d.name for d in cur.description], cur.fetchall()
    except psycopg.Error as e:
        return e.sqlstate


def main():
    names = sys.argv[1:] or CASES
    admin = psycopg.connect(autocommit=True)
    bad = 0
    for name in names:
        query, args, change, role = CASES[name]
        admin.execute(SETUP)
        admin.execute("revoke sn_owner from sn_user")
        with connect(role) as before:
            was = [answer(before, query, args) for _ in range(3)]
        # one session has the statement open across the change: its next run reads what a new one does
        with connect(role) as open_session:
            answer(open_session, query, args)
            admin.execute(change)
            with connect(role) as after, connect(role) as fresh:
                got, want = answer(after, query, args), answer(fresh, query + " /* unseen */", args)
        ok = got == want and all(w == was[0] for w in was)
        bad += not ok
        print(name, "ok" if ok else f"WRONG: {got}, a session that never saw it: {want}; before: {was[0]}", flush=True)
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
    admin.execute("drop schema sn_a, sn_b cascade; drop role sn_user; drop role sn_owner")
    sys.exit(bad != 0)


main()
