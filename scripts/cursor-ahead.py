#!/usr/bin/env python3
"""Statements read through cursors, in parts, on a server given by its connection string: prints a transcript to compare with PostgreSQL's.

    cursor-ahead.py "host=... user=... dbname=..." > ours; the same against PostgreSQL 19; diff

A cursor may stop before its end. A program lowered for a reader that takes every row serves it all the same, a count at a
time, when what it reads ahead leaves no trace; else the cursor is refused (0A000: FOR UPDATE, nextval, user functions)."""
import itertools
import re
import sys
import threading
import time

import psycopg
from psycopg import pq

SETUP = """
drop schema if exists cur_ahead cascade; create schema cur_ahead; set search_path = cur_ahead; set timezone = 'UTC';
create table t(id int primary key, p int, v numeric, s text);
insert into t select g, case when g % 10 = 1 then null else g - 1 end, g * 1.5, 'n' || g % 7 from generate_series(1, 400) g;
create table u(id int, t int, d int); insert into u select g, g % 100, g % 9 from generate_series(1, 900) g; create index on u(t);
create sequence sq; create table log(n int);
create table o(id int primary key, st int); insert into o select g, g % 2 from generate_series(1, 200) g;
create table i(id int primary key, oid int, q int, d int); insert into i select g, 1 + g % 200, g, 1 + g % 5 from generate_series(1, 600) g;
create function trace(x int) returns int language plpgsql volatile as $$ begin insert into log values (x); return x; end $$;
analyze;
"""
RUN = "with recursive r as (select id, p, 1 as n from t where p is null union all select t.id, t.p, r.n + 1 from t join r on t.p = r.id)"
Q = {
    "grouped": RUN + ", b as (select r.id, r.n, count(u.id) c from r left join u on u.t = r.id group by 1, 2) select * from b join t using (id) order by id",
    "read twice": RUN + ", b as materialized (select id, n from r where n > 1) select * from (select * from b union all select id, n from r) x order by id, n",
    "unordered": RUN + ", b as materialized (select id, n from r where n > 1) select * from b union all select id, n from r",
    "raises late": RUN + ", b as materialized (select id, n from r where n > 1) select id, 100 / (id - 390) as q from (select * from b union all select id, n from r) x order by id",
    # no program is lowered for a reader that may stop: the sorted CTE under a LIMIT
    "limited": RUN + ", b as materialized (select id, n from r order by id) select id, n from b limit 300",
    "random": RUN + ", b as materialized (select id, n from r where n > 1) select id, random() < 2 as ok, clock_timestamp() > 'epoch' as later, gen_random_uuid() is not null as u from (select * from b union all select id, n from r) x order by id",
}
# A plan Gravity refuses, whose replacement it takes: the row marks forbid reading ahead, not planning again.
REPLANNED = {
    "for update, planned again": "select o.id from cur_ahead.o o join cur_ahead.i i on i.oid = o.id where i.q / i.d > 1 for update of o",
    "for update in a loop": "do $$ declare n int := 0; r record; begin for r in select o.id from o join i on i.oid = o.id where i.q / i.d > 1 for update of o loop n := n + 1; end loop; raise notice '%', n; end $$",
    "a write over it": "with x as (insert into log select o.id from o join i on i.oid = o.id where i.q / i.d > 1 returning n) select count(*) from x",
}
THROUGH = ", s(n) as (select n from r union all select r.n from s join r on r.n = s.n where s.n < 0) select n from s"
ENDLESS = {
    "endless": "with recursive r(n) as (select 1 union all select n + 1 from r)" + THROUGH,
    "endless, distinct": "with recursive r(n) as (select 1 union select n + 1 from r)" + THROUGH,
    "endless, every row filtered out": "with recursive r(n) as (select 1 union all select n + 1 from r), s(n) as (select n from r where n < 0 union all select r.n from s join r on r.n = s.n) select n from s",
    "endless, distinct, every row filtered out": "with recursive r(n) as (select 1 union select n + 1 from r), s(n) as (select n from r where n < 0 union all select r.n from s join r on r.n = s.n) select n from s",
    "endless, wide rows": "with recursive r(n, w) as (select 1, repeat('x', 4000) union all select n + 1, repeat('y', 4000 + n % 7) from r), s(n, w) as (select n, w from r union all select r.n, r.w from s join r on r.n = s.n where s.n < 0) select n, length(w) from s",
    "endless, distinct, wide rows": "with recursive r(n, w) as (select 1, repeat('x', 4000) union select n + 1, repeat('y', 4000 + n % 7) from r), s(n, w) as (select n, w from r union all select r.n, r.w from s join r on r.n = s.n where s.n < 0) select n, length(w) from s",
    # no term of these can raise an error, so nothing but their memory stands in the way of reading them ahead
    "endless, no error": "with recursive r(n, w) as (select 1, repeat('x', 4000) union all select n, w from r), s(n, w) as (select n, w from r union all select r.n, r.w from s join r on r.n = s.n where s.n < 0) select n, length(w) from s",
    "endless, no error, distinct": "with recursive r(n, m) as (select id, id from generate_series(1, 9000) id union select r.m, a.id from r, (select id from generate_series(1, 9000) id) a), s(n) as (select n from r union all select r.n from s join r on r.n = s.n where s.n < 0) select n from s",
    "endless, no error, every row filtered out": "with recursive r(n, w) as (select 1, repeat('x', 4000) union all select n, w from r), s(n) as (select n from r where n < 0 union all select r.n from s join r on r.n = s.n) select n from s",
    "endless, a wide generation": "with recursive r(n) as (select id from t union select r.n + 100000 + t.id from r join t on t.id <= 100)" + THROUGH,
}
TRACED = {
    "nextval": RUN + ", b as materialized (select id, n from r where n > 1) select id, nextval('sq') > 0 from (select * from b union all select id, n from r) x",
    "user function": RUN + ", b as materialized (select id, n from r where n > 1) select id, trace(id) from (select * from b union all select id, n from r) x",
    "for update": RUN + ", b as materialized (select id, n from r where n > 1) select t.id from t join (select id from b union all select id from r) x on x.id = t.id for update of t",
}


# User code a cursor's program could run ahead of its reader: an error of it held for a row no one reads would leave its
# owner's rights and settings with the session. Each is refused, or served row by row; the session is its own after.
OWNED = """create role cur_ahead_low; grant usage, create on schema cur_ahead to cur_ahead_low; grant select on t, u to cur_ahead_low;
create table hidden(x int);
create function f_plpgsql(int) returns int language plpgsql stable security definer set work_mem = '5MB' as $$ begin if $1 = 5 then raise exception 'five'; end if; return $1; end $$;
create function f_immutable(int) returns int language plpgsql immutable security definer set work_mem = '5MB' as $$ begin if $1 = 5 then raise exception 'five'; end if; return $1; end $$;
create function f_sql(int) returns int language sql stable security definer as $$ select 100 / ($1 - 5) $$;
create function f_internal(int, int) returns int language internal stable strict security definer as 'int4div';
create type pair as (a int);
create function pair_eq(pair, pair) returns bool language plpgsql immutable security definer set work_mem = '5MB' as $$ begin if $1.a = 5 then raise exception 'five'; end if; return $1.a = $2.a; end $$;
create operator === (leftarg = pair, rightarg = pair, procedure = pair_eq);
create function to_pair(int) returns pair language plpgsql immutable security definer set work_mem = '5MB' as $$ begin if $1 = 5 then raise exception 'five'; end if; return row($1)::pair; end $$;
create cast (int as pair) with function to_pair(int);
create domain checked as int check (f_immutable(value) > 0)"""
OWNED_IN = {
    "plpgsql": "f_plpgsql(n)", "immutable": "f_immutable(n)", "sql": "f_sql(n)", "internal": "f_internal(100, n - 5)",
    "operator": "(row(n)::pair === row(n)::pair)::int", "cast": "((n::pair).a)", "domain": "n::checked::int",
    "a row's comparison": "(row(row(n)::pair) = row(row(n)::pair))::int", "output": "length(concat(row(n)::pair))",
}


def main():
    global OTHER
    OTHER = sys.argv[1]
    con = psycopg.connect(OTHER, autocommit=True)
    c = con.pgconn

    def show(label, r):
        ok = r.status in (pq.ExecStatus.TUPLES_OK, pq.ExecStatus.COMMAND_OK)
        if not ok:
            state = r.error_field(pq.DiagnosticField.SQLSTATE).decode()
            print(f"  {label}: {state}" + ("" if state == "0A000" else " " + r.error_field(pq.DiagnosticField.MESSAGE_PRIMARY).decode()))
            return False
        rows = [tuple((r.get_value(i, j) or b"\\N").decode() for j in range(r.nfields)) for i in range(r.ntuples)]
        print(f"  {label}: {r.command_status.decode()}", *(rows if len(rows) < 9 else rows[:4] + ["..."] + rows[-4:]))
        return True

    def run(name, *steps):
        print(name)
        for s in steps:
            show(s if len(s) < 50 else s[:46] + "...", c.exec_(s.encode()))

    for s in SETUP.split(";\n"):
        if s.strip():
            r = c.exec_(s.encode())
            assert r.status in (pq.ExecStatus.TUPLES_OK, pq.ExecStatus.COMMAND_OK), r.error_message
    for n, q in Q.items():
        parts = ["fetch 1 from c", "fetch 7 from c", "move 3 from c", "fetch 5 from c", "fetch all from c", "fetch 1 from c", "close c"]
        run(f"{n}: parts", "begin", f"declare c no scroll cursor for {q}", *parts, "commit")
        run(f"{n}: closed early", "begin", f"declare c cursor for {q}", "fetch 2 from c", "close c", "select count(*) from t", "commit")
        run(f"{n}: scroll", "begin", f"declare c scroll cursor for {q}", "fetch 4 from c", "fetch backward 2 from c", "fetch absolute 6 from c", "fetch first from c", "fetch all from c", "fetch last from c", "rollback")
        run(f"{n}: hold", "begin", f"declare c cursor with hold for {q}", "fetch 2 from c", "commit", "fetch 3 from c", "fetch all from c", "close c")
        run(f"{n}: two at once", "begin", f"declare a cursor for {q}", f"declare b cursor for {q}", "fetch 2 from a", "fetch 3 from b", "fetch 2 from a", "fetch all from b", "fetch all from a", "commit")
        run(f"{n}: a savepoint", "begin", "savepoint s", f"declare c cursor for {q}", "fetch 2 from c", "rollback to s", "fetch 1 from c", "rollback")
        run(f"{n}: plpgsql", "do $$ declare r record; n int := 0; c cursor for " + q + "; begin open c; fetch c into r; fetch c into r; raise notice 'second'; close c; for r in " + q + " loop n := n + 1; exit when n = 60; end loop; if n <> 60 then raise exception 'loop %', n; end if; end $$")
        # the protocol's portals: a bounded Execute, a named portal
        for portal in ("", "p"):
            print(f"{n}: max_rows, portal {portal!r}")
            for what, rows in bounded(con, q, portal, [3, 5, 0]):
                print("  ", what, rows)
    # what happens to the tables between two FETCHes
    q = Q["read twice"]
    for what in ("update t set v = v + 1, p = null", "delete from t", "delete from u", "insert into t select g, 1, 0, 'new' from generate_series(1000, 1500) g", "truncate t", "drop table t cascade", "alter table t add column more int", "create index on t(p)", "vacuum t"):
        run(f"between: {what}", "begin", f"declare c cursor for {q}", "fetch 2 from c", what, "fetch 3 from c", "fetch all from c", "rollback")
    run("opened outside a savepoint", "begin", f"declare c cursor for {q}", "savepoint s", "fetch 2 from c", "delete from t", "rollback to s", "fetch 2 from c", "savepoint s2", "close c", "rollback to s2", "fetch 1 from c", "rollback")
    zoned = RUN + ", b as materialized (select id, n from r where n > 1) select id, to_char('2024-01-01 12:00+00'::timestamptz + id * interval '1 hour', 'HH24 TZH') from (select * from b union all select id, n from r) x"
    # rows read ahead hold the setting of their run: a fetch after it moved is refused, after any other setting it is not
    for set in "timezone = 'Asia/Tokyo'", "statement_timeout = '1min'":
        run(f"set between: {set}", "begin", f"declare c cursor for {zoned}", "fetch 2 from c", f"set local {set}", "fetch 2 from c", "rollback")
    # what else a STABLE expression reads: a setting by name, the array style, the catalogs, the current user
    def stable(e, before, between, after="fetch 2 from c"):
        named = RUN + f", b as materialized (select id, n, ({e})::text a from r where n > 1) select id, a from (select * from b union all select id, n, '' from r) x"
        run(f"between: {between}", "begin", *before, f"declare c cursor for {named}", "fetch 2 from c", between, after, "rollback")
    stable("current_setting('application_name')", ["set local application_name = 'one'"], "set local application_name = 'two'")
    stable("array[id::text, null]", ["create temp table z(i int)"], "set local array_nulls = off")
    stable("'renamed'::regclass", ["create table renamed(i int)"], "alter table renamed rename to other")
    stable("to_char(now(), 'YYYY') is null", ["create table renamed(i int)"], "alter table renamed rename to other")
    stable("current_user", ["create role cur_ahead_r", "create function definer() returns text language plpgsql security definer as $$ declare c refcursor := 'c'; r record; begin fetch c into r; return r.a; end $$", "alter function definer() owner to cur_ahead_r", "grant usage on schema cur_ahead to cur_ahead_r"], "select 1", "select definer()")
    # a term that raises after its third row, read through a CTE and then alone: PostgreSQL returns the three rows and raises at
    # the fourth; where the second arm's rows would fill the FETCH, ours cannot tell and refuses (docs/conformance/tie-ordering.md)
    late = "with recursive r(n) as (select 1 union all select n + 1 + 0 / (n - 3) from r where n < 9), x as materialized (select n from r) select n from x union all select n from r"
    for k in 3, 5, 7, "all":
        run(f"raises at the fourth row: fetch {k}", "begin", f"declare c cursor for {late}", f"fetch {k} from c", "rollback")
    moving(c, run, show)
    # the disk is bounded as PostgreSQL's is: a finite store past the limit
    run("temp_file_limit", "set work_mem = '64kB'", "set temp_file_limit = '20MB'", "begin", "declare c cursor for with x as materialized (select g, repeat('x', 1000) w from generate_series(1, 200000) g) select x.g, length(x.w) from x union all select g, 0 from x", "fetch 2 from c", "fetch all from c", "rollback", "reset all", "set search_path = cur_ahead", "set timezone = 'UTC'")
    run("parallel", *PARALLEL, "begin", f"declare c cursor for {q}", "fetch 2 from c", "fetch 2 from c", "fetch all from c", "commit", "reset all", "set search_path = cur_ahead", "set timezone = 'UTC'")
    for n, q in REPLANNED.items():
        if q.startswith("select"):
            run(n, "begin", f"declare c cursor for {q}", "fetch 2 from c", "fetch all from c", "rollback")
        else:
            run(n, q)
    # a statement that never ends, whose reader stops: PostgreSQL returns the rows, the bounded run gives the refusal
    before = resident(con)
    for how in (), PARALLEL:
        for n, q in ENDLESS.items():
            t = time.time()
            run(n + (", parallel" if how else ""), *how, "set statement_timeout = '10s'", "begin", f"declare c cursor for {q}", "fetch 10 from c", "rollback", "select 1", "reset all", "set search_path = cur_ahead", "set timezone = 'UTC'")
            print(f"{n}: {time.time() - t:.1f} s, {(resident(con) - before) >> 10} MB over the start", file=sys.stderr)
    # the refused runs gave their memory back: what they left does not grow with their number
    print("memory back:", resident(con) - before < 256 << 10)
    canceled(con)
    for s in OWNED.split(";\n"):
        r = c.exec_(s.encode())
        assert r.status == pq.ExecStatus.COMMAND_OK, (s, r.error_message)
    probe = "select current_user, current_setting('work_mem'), has_table_privilege('hidden', 'select')"
    for n, e in OWNED_IN.items():
        forms = {
            "a row": f"select n, {e} from (select id n from t) t order by n",
            "a recursion": f"with recursive r(n) as (select 1 union all select n + 1 from r where n < 50 and {e} is not null) select n from r",
            "read ahead": f"with recursive r(n) as (select 1 union all select n + 1 from r where n < 50 and {e} is not null), x as materialized (select n from r) select n from x union all select n from r",
        }
        for f, q in forms.items():
            # another role's cursor: what the function leaves behind would be the owner's rights
            run(f"{n}, {f}", "set role cur_ahead_low", "begin", f"declare c cursor for {q}", "fetch 3 from c", probe, "close c", probe, "rollback", probe, "reset role")
    for n, q in TRACED.items():
        run(f"{n}: traced", "begin", f"declare c cursor for {q}", "fetch 1 from c", "rollback", "select last_value, is_called from sq", "select count(*) from log")
        show("plain", c.exec_(f"select count(*) from ({q}) x".encode() if n != "for update" else q.encode()))
        c.exec_(b"truncate log; alter sequence sq restart")


def moving(c, run, show):
    """What a row read ahead would hold as it was at the first FETCH, where PostgreSQL computes it at the FETCH that returns it."""
    few = "with recursive r(id) as (select 1 union all select id + 1 from r where id < 9)"
    ahead = lambda e: few + f", b as materialized (select id, ({e})::text v from r) select * from b union all select id, null from r"
    seed = lambda e: re.sub(r"\bid\b", "1", e)
    # the value is the recursion's own, which is read whole
    within = lambda e: f"with recursive r(id, v) as (select 1, ({seed(e)})::text union all select id + 1, ({e})::text from r where id < 9), b as materialized (select id, v from r) select * from b union all select id, null from r"
    # the clock and the statement's own time: the second row is read half a second later
    clocks = {"clock_timestamp": "extract(epoch from clock_timestamp())", "timeofday": "extract(epoch from timeofday()::timestamptz)", "statement_timestamp": "extract(epoch from statement_timestamp())"}
    for (name, e), (where, shape) in itertools.product(clocks.items(), (("read through", ahead), ("in the recursion", within))):
        got = []
        print(f"moves between fetches: {name}, {where}")
        for step in ("begin", f"declare c cursor for {shape(e)}", "fetch 1 from c", "select pg_sleep(0.5)", "fetch 1 from c", "rollback"):
            r = c.exec_(step.encode())
            if r.status == pq.ExecStatus.FATAL_ERROR:
                show(step[:40], r)
            elif step.startswith("fetch"):
                got.append(float(r.get_value(0, 1)))
        if len(got) == 2:
            print("  later at the second fetch:", got[1] - got[0] > 0.4)
    for name, e, between in (
        ("random", "random()", "select setseed(0.5)"),
        ("random over a range", "random(1, 1000000)", "select setseed(0.5)"),
        ("float8 to text", "id / 7.0::float8", "set local extra_float_digits = 0"),
        ("point to text", "point(id / 7.0, 0)", "set local extra_float_digits = 0"),
        ("bytea to text", "decode('0a', 'hex')", "set local bytea_output = 'escape'"),
        ("quote_ident", "quote_ident('a' || id)", "set local quote_all_identifiers = on"),
        ("xid if assigned", "pg_current_xact_id_if_assigned() is null", "insert into log values (1)"),
        ("prepared statements", "(select count(*) from pg_prepared_statements)", "prepare moved as select 1"),
        ("its own cursors", "(select count(*) from pg_cursors)", "declare d cursor for select 1"),
    ):
        first = ["select setseed(0.1)"] if "setseed" in between else []
        for where, shape in ("read through", ahead), ("in the recursion", within):
            run(f"moves between fetches: {name}, {where}", "begin", *first, f"declare c cursor for {shape(e)}", "fetch 2 from c", between, "fetch 2 from c", "rollback", "deallocate all")
    # an ordinary cursor computes a block of rows ahead too
    run("moves between fetches: an ordinary cursor", "begin", "declare c cursor for select id, (id / 7.0::float8)::text from t", "fetch 2 from c", "set local extra_float_digits = 0", "fetch 2 from c", "rollback")
    # held at the commit: the rows left are computed then
    for scroll in "scroll", "no scroll":
        run(f"held after a setting moved, {scroll}", "begin", f"declare c {scroll} cursor with hold for {ahead("to_char('2024-01-01 12:00+00'::timestamptz, 'HH24')")}", "fetch 2 from c", "set timezone = 'Asia/Tokyo'", "commit", "fetch 2 from c", *(["fetch backward 3 from c"] if scroll == "scroll" else []), "close c", "set timezone = 'UTC'")
    # a finite input PostgreSQL streams: read ahead it would fill the disk
    wide = few + ", x as materialized (select r.id, g, repeat('x', 1000) w from r, generate_series(1, 200000) g) select id, g, length(w) from x union all select id, 0, 0 from r"
    late = "with recursive r(id) as (select g from generate_series(1, 9) g union select id from r), s(id, g, w) as (select r.id, g, repeat('x', 1000) from r, generate_series(1, 200000) g union all select r.id, s.g, s.w from s join r on r.id = s.id where s.g is null) select id, g, length(w) from s"
    for name, q in ("read through", wide), ("a recursion's seed", late):
        for limit in "40MB", "-1":
            run(f"a wide finite input, {name}, temp_file_limit {limit}", "set work_mem = '64kB'", f"set temp_file_limit = '{limit}'", "begin", f"declare c cursor for {q}", "fetch 2 from c", "rollback", "reset all", "set search_path = cur_ahead", "set timezone = 'UTC'")
    # another plan of a refused cursor: PostgreSQL's raises, or takes a number, at another row
    for q in ("create table ma(k int primary key, v int); insert into ma select g, g % 7 from generate_series(1, 3000) g; create table mb(k int primary key, v int); insert into mb select g, g % 5 from generate_series(1, 3000) g",
              "create table mp(k int, v int) partition by range (k); create table mp1 partition of mp for values from (0) to (1000); create table mp2 partition of mp for values from (1000) to (4000); insert into mp select g, g % 3 from generate_series(1, 3000) g; create index on mp(k)", "vacuum analyze ma, mb, mp"):
        c.exec_(q.encode())
    three = "select ma.k from ma join mb on mb.k = ma.k where {a} union select mb.k from mb where {b} union select mp.k from mp"
    for name, a, b in (("quiet", "true", "true"), ("raises", "ma.k / (ma.k - 1501) > -9000", "true"), ("nextval", "nextval('sq') > 0", "true")):
        run(f"three arms, {name}", "begin", f"declare c cursor for {three.format(a=a, b=b)}", "fetch 3 from c", "fetch 3 from c", "rollback", "select is_called from sq")
        c.exec_(b"alter sequence sq restart")
    # a column definition list's types run their input functions for every row, columns no one reads too
    for q in ("create sequence filled", "create function counted(v int) returns bool language plpgsql as $$ begin perform nextval('filled'); return true; end $$", "create domain counted_int as int check (counted(value))", "create type holder as (d counted_int)"):
        c.exec_(q.encode())
    data = '[{"n": 1, "d": 7, "h": {"d": 1}}, {"n": 2, "d": 8, "h": {"d": 2}}]'
    for name, f in {
        "a domain": f"json_to_recordset('{data}') as x(n int, d counted_int)",
        "a composite over it": f"json_to_recordset('{data}') as x(n int, h holder)",
        "rows from": f"rows from (generate_series(1, 2), json_to_recordset('{data}') as (n int, d counted_int)) as x(n, m, d)",
        "json_table": f"json_table('{data}', '$[*]' columns (n int path '$.n', d counted_int path '$.d')) as x",
        "builtin types": f"json_to_recordset('{data}') as x(n int, d int)",
    }.items():
        q = f"with recursive r(id) as (select 1 union all select r.id + 1 from r join (select x.n from {f} offset 0) y on y.n = 1 where r.id < 9), b as materialized (select id from r) select id from b union all select id from r"
        run(f"columns filled and not read: {name}", "begin", f"declare c cursor for {q}", "fetch 1 from c", "select is_called from filled", "rollback")
        c.exec_(b"alter sequence filled restart")
    # a whole Agg hands its groups on one a FETCH: its target list is evaluated then
    arms = "select ma.k from ma join mb on mb.k = ma.k union all select mb.k from mb union all select mp.k from mp"
    for name, e in (("raises late", "100 / (k - 1501)"), ("draws", "nextval('sq')")):
        for off in "enable_sort", "enable_hashagg":
            run(f"grouped arms, {name}, {off} off", f"set {off} = off", "begin", f"declare c cursor for select count(*) n, {e} e from ({arms}) x group by k", "fetch 1 from c", "rollback", "select last_value < 5 from sq", f"reset {off}")
            c.exec_(b"alter sequence sq restart")
    serializable(c, run)


def serializable(c, run):
    """A cursor stopped early under SERIALIZABLE: a row it did not return is no conflict."""
    other = psycopg.connect(OTHER, autocommit=True).pgconn
    o = lambda s: other.exec_(s.encode())
    o("set search_path = cur_ahead")
    run("serializable: tables", "create table sa(id int primary key, p int)", "insert into sa select g, nullif(g - 1, 0) from generate_series(1, 2000) g", "create index on sa(p)", "create table sb(id int primary key, n int)", "insert into sb values (1, 0)", "vacuum analyze sa, sb")
    q = "with recursive r(id) as (select id from sa where id = 1 union all select sa.id from r join sa on sa.p = r.id), b as materialized (select id from r) select id from b union all select id from r"
    run("serializable: the reader", "set enable_seqscan = off", "begin isolation level serializable", f"declare c cursor for {q}", "fetch 2 from c")
    for s in ("begin isolation level serializable", "select n from sb where id = 1", "update sa set p = p where id = 1900"):
        o(s)
    run("serializable: its write", "update sb set n = 1 where id = 1")
    r = o("commit")
    print("  the writer:", r.command_status.decode() or r.error_field(pq.DiagnosticField.SQLSTATE).decode())
    run("serializable: the end", "commit", "reset enable_seqscan")


PARALLEL = ("set parallel_setup_cost = 0", "set parallel_tuple_cost = 0", "set min_parallel_table_scan_size = 0")


def resident(con):
    """The serving process's resident memory, kB."""
    r = con.pgconn.exec_(b"select substring(pg_read_file('/proc/self/status', 0, 8192) from 'VmRSS:\\s+(\\d+)')")
    return int(r.get_value(0, 0))


def canceled(con):
    """A cancel during a FETCH that sorts what never ends, and the session after it."""
    c = con.pgconn
    c.exec_(b"begin")
    c.exec_(b"declare c cursor for with recursive r(n) as (select 1 union all select n + 1 from r) select n from r order by n desc")
    threading.Timer(1, lambda: c.get_cancel().cancel()).start()
    r = c.exec_(b"fetch 1 from c")
    print("canceled:", r.error_field(pq.DiagnosticField.SQLSTATE).decode(), c.exec_(b"rollback").command_status.decode(), c.exec_(b"select 1").command_status.decode())


def bounded(con, q, portal, counts):
    """The same portal executed `counts` rows at a time, by hand over the wire of a second connection."""
    import socket
    import struct

    info = con.info
    s = socket.create_connection((info.host, info.port))
    msg = lambda t, b: t + struct.pack("!i", len(b) + 4) + b
    z = lambda x: x.encode() + b"\0"
    body = struct.pack("!i", 196608) + z("user") + z(info.user) + z("database") + z(info.dbname) + z("options") + z("-c search_path=cur_ahead -c timezone=UTC") + b"\0"
    s.sendall(struct.pack("!i", len(body) + 4) + body)
    f = s.makefile("rb")

    def read():
        t = f.read(1)
        n = struct.unpack("!i", f.read(4))[0] - 4
        return t, f.read(n)

    import base64
    import hashlib
    import hmac
    import os

    nonce = base64.b64encode(os.urandom(12)).decode()
    first = f"n=,r={nonce}"
    while True:
        t, b = read()
        if t == b"Z":
            break
        if t == b"E":
            raise RuntimeError(b)
        if t != b"R":
            continue
        k = struct.unpack("!i", b[:4])[0]
        if k == 10:
            m = ("n,," + first).encode()
            s.sendall(msg(b"p", z("SCRAM-SHA-256") + struct.pack("!i", len(m)) + m))
        elif k == 11:
            srv = b[4:].decode()
            a = dict(x.split("=", 1) for x in srv.split(","))
            salted = hashlib.pbkdf2_hmac("sha256", info.password.encode(), base64.b64decode(a["s"]), int(a["i"]))
            ck = hmac.new(salted, b"Client Key", hashlib.sha256).digest()
            last = f"c=biws,r={a['r']}"
            sig = hmac.new(hashlib.sha256(ck).digest(), f"{first},{srv},{last}".encode(), hashlib.sha256).digest()
            s.sendall(msg(b"p", (last + ",p=" + base64.b64encode(bytes(x ^ y for x, y in zip(ck, sig))).decode()).encode()))
        elif k == 3:
            s.sendall(msg(b"p", z(info.password)))
    s.sendall(msg(b"Q", z("begin")))
    while read()[0] != b"Z":
        pass
    out = msg(b"P", z("") + z(q) + struct.pack("!h", 0)) + msg(b"B", z(portal) + z("") + struct.pack("!hhh", 0, 0, 0))
    for n in counts:
        out += msg(b"E", z(portal) + struct.pack("!i", n))
    s.sendall(out + msg(b"S", b""))
    rows, res = [], []
    while True:
        t, b = read()
        if t == b"D":
            k, i, row = struct.unpack("!h", b[:2])[0], 2, []
            for _ in range(k):
                n = struct.unpack("!i", b[i : i + 4])[0]
                i += 4
                row.append(None if n < 0 else b[i : i + n].decode())
                i += max(n, 0)
            rows.append(tuple(row))
        elif t in (b"C", b"s", b"E"):
            what = {b"C": "complete", b"s": "suspended", b"E": "error"}[t]
            if t == b"E":
                f_ = {x[:1]: x[1:].decode() for x in b.split(b"\0") if x}
                what += " " + f_[b"C"]
            res.append((f"{what} {len(rows)}", rows if len(rows) < 9 else rows[:3] + ["..."] + rows[-3:]))
            rows = []
        elif t == b"Z":
            s.sendall(msg(b"X", b""))
            s.close()
            return res


if __name__ == "__main__":
    main()
