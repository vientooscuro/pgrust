"""SQL function bodies across connections: what one backend parsed and planned, another may copy.

Prints a transcript that must be the same on PostgreSQL and on PGRust. Creates the schemas fnshare, fnshare_a and
fnshare_b and drops them at the end.
"""

import sys

import psycopg
from psycopg import pq


def transcript(connect):
    out = []

    def show(r):
        if r.status in (pq.ExecStatus.COMMAND_OK, pq.ExecStatus.TUPLES_OK):
            return [[(r.get_value(i, j) or b"NULL").decode() for j in range(r.nfields)] for i in range(r.ntuples)]
        return "ERR " + (r.error_field(pq.DiagnosticField.SQLSTATE) or b"?").decode()

    def Q(c, s):
        return show(c.exec_(s.encode()))

    def P(c, s, a=()):
        return show(c.exec_params(s.encode(), [x if x is None else str(x).encode() for x in a]))

    def log(k, v):
        out.append(f"{k}: {v}")

    held = []

    def conn():
        db = connect()
        held.append(db)
        Q(db.pgconn, "set default_transaction_read_only = off")
        return db.pgconn

    s = conn()
    for stmt in """
        drop schema if exists fnshare, fnshare_a, fnshare_b cascade;
        create schema fnshare; create schema fnshare_a; create schema fnshare_b;
        create table fnshare.t(k int primary key, v text, n int);
        insert into fnshare.t select i, 'v' || i, i % 7 from generate_series(1, 2000) i;
        create table fnshare_a.p(k int primary key, v text); insert into fnshare_a.p values (1, 'from a');
        create table fnshare_b.p(k int primary key, v text); insert into fnshare_b.p values (1, 'from b');
        analyze fnshare.t; analyze fnshare_a.p; analyze fnshare_b.p;
        create function fnshare.lookup(int) returns text stable language sql as 'select v from fnshare.t where k = $1';
        create function fnshare.total() returns bigint stable language sql as 'select count(*) from fnshare.t';
        create function fnshare.poly(anyelement) returns text stable language sql as
            'select pg_typeof($1)::text || '':'' || $1::text || '':'' || count(*)::text from fnshare.t where k < 4';
        create function fnshare.pinned() returns text stable language sql set search_path = fnshare_a as
            'select v from p where k = 1';
        set search_path = fnshare_a;
        create function fnshare.floating() returns text stable language sql as 'select v from p where k = 1';
        create function fnshare.p_oid() returns oid stable language sql as 'select ''p''::regclass::oid';
        create function fnshare.which_p(int) returns text stable language sql as
            'select n.nspname || v from fnshare.t, pg_class c join pg_namespace n on n.oid = c.relnamespace
              where k = $1 and c.oid = fnshare.p_oid()';
        reset search_path;
        create function fnshare.steps(int) returns text stable language sql as
            'select n from fnshare.t where k = $1; select v from fnshare.t where k = $1 + 1';
        create function fnshare.several(int) returns setof text stable language sql as
            'select v from fnshare.t where k <= $1 order by k';
        create function fnshare.wholerow(int) returns fnshare.t stable language sql as
            'select * from fnshare.t where k = $1';
        create function fnshare.stamped(int) returns text stable language sql as
            'select ''2024-01-01 00:00:00+00''::timestamptz::text || v from fnshare.t where k = $1';
        create function fnshare.counted(int) returns bigint volatile language sql as
            'select count(*) from fnshare.t where n = $1';
        create function fnshare.packed(int) returns text stable language sql as
            'select jsonb_build_object(''k'', v, ''at'', ''2024-01-01 00:00:00+00''::timestamptz, ''d'', date ''2024-02-03'',
                                        ''tags'', ''{a,b}''::text[])::text
               from fnshare.t where k = $1';
        create function fnshare.clocked(int) returns text stable language sql as
            'select (''tomorrow''::date - ''today''::date)::text || v from fnshare.t where k = $1';
        create function fnshare.now_lit() returns timestamptz stable language sql as 'select ''now''::timestamptz';
        create function fnshare.fixed_lit() returns timestamptz stable language sql as
            'select ''2024-01-01 00:00:00+00''::timestamptz';
        create function fnshare.fresh(int) returns text stable language sql as
            'select (fnshare.now_lit() = now())::text || (fnshare.fixed_lit() < now())::text || v from fnshare.t where k = $1';
        create function fnshare.steady(int) returns text stable language sql as
            'select (fnshare.fixed_lit() < now())::text || v from fnshare.t where k = $1'
    """.split(";\n"):
        r = Q(s, stmt)
        if r != []:
            log("setup", (stmt.strip()[:40], r))

    calls = [
        ("lookup", "select fnshare.lookup($1::int)", [3]),
        ("rows", "select sum(length(fnshare.lookup(k))), count(*) from fnshare.t where k <= $1::int", [40]),
        ("total", "select fnshare.total() + $1::int", [0]),
        ("poly-int", "select fnshare.poly($1::int)", [5]),
        ("poly-text", "select fnshare.poly($1::text)", ["five"]),
        ("poly-num", "select fnshare.poly($1::numeric)", ["5.50"]),
        ("pinned", "select fnshare.pinned() || $1::text", ["!"]),
        ("steps", "select fnshare.steps($1::int)", [7]),
        ("several", "select fnshare.several($1::int)", [3]),
        ("wholerow", "select (fnshare.wholerow($1::int)).*", [9]),
        ("wholerow-text", "select fnshare.wholerow($1::int)::text", [9]),
        ("stamped", "select fnshare.stamped($1::int)", [2]),
        ("counted", "select sum(fnshare.counted(n)) from fnshare.t where k <= $1::int", [10]),
        ("packed", "select fnshare.packed($1::int)", [4]),
        ("clocked", "select fnshare.clocked($1::int)", [4]),
        ("fresh", "select fnshare.fresh($1::int)", [4]),
        ("steady", "select fnshare.steady($1::int)", [4]),
        ("fresh-top", "select (fnshare.now_lit() = now())::text || v from fnshare.t where k = $1::int", [4]),
        ("steady-top", "select (fnshare.fixed_lit() < now())::text || v from fnshare.t where k = $1::int", [4]),
    ]

    def sweep(tag, c, only=None):
        for name, sql, args in calls:
            if only is None or name in only:
                log(f"{tag} {name}", P(c, sql, args))

    # A plans and publishes, B and C are fresh connections of a warm server.
    a = conn()
    sweep("a1", a)
    sweep("a2", a)
    b = conn()
    sweep("b1", b)
    c = conn()
    Q(c, "begin")
    sweep("c1", c)
    Q(c, "rollback")

    # The session's own search path names the body's tables; a SET clause pins them.
    for tag, path in (("pa", "fnshare_a"), ("pb", "fnshare_b"), ("pa2", "fnshare_a")):
        d = conn()
        Q(d, f"set search_path = {path}")
        log(f"{tag} floating", P(d, "select fnshare.floating() || $1::text", ["?"]))
        log(f"{tag} pinned", P(d, "select fnshare.pinned() || $1::text", ["?"]))
        log(f"{tag} which_p", P(d, "select fnshare.which_p($1::int)", [4]))
        log(f"{tag} which_p-top", P(d, "select n.nspname || $1::text from pg_class c join pg_namespace n on n.oid = c.relnamespace "
                                       "where c.oid = fnshare.p_oid()", ["?"]))
        Q(b, f"set search_path = {path}")
        log(f"{tag} b floating", P(b, "select fnshare.floating() || $1::text", ["?"]))
    Q(b, "reset search_path")
    log("pn floating", P(b, "select fnshare.floating() || $1::text", ["?"]))

    # A relation of the same name appears earlier in the path of a body's regclass literal.
    paths = []
    for i in range(2):
        d = conn()
        Q(d, "set search_path = fnshare, fnshare_a")
        paths.append(d)
        log(f"rc{i} which_p", P(d, "select fnshare.which_p($1::int)", [4]))
        log(f"rc{i} which_p-top", P(d, "select n.nspname || $1::text from pg_class c join pg_namespace n on n.oid = c.relnamespace "
                                       "where c.oid = fnshare.p_oid()", ["?"]))
    Q(s, "create table fnshare.p(k int)")
    d = conn()
    Q(d, "set search_path = fnshare, fnshare_a")
    for i, x in enumerate(paths + [d]):
        log(f"rc-after{i} which_p", P(x, "select fnshare.which_p($1::int)", [4]))
        log(f"rc-after{i} which_p-top", P(x, "select n.nspname || $1::text from pg_class c join pg_namespace n on n.oid = c.relnamespace "
                                             "where c.oid = fnshare.p_oid()", ["?"]))
    Q(s, "drop table fnshare.p")

    # A session setting the body's literals read.
    d = conn()
    Q(d, "set timezone = 'Asia/Tokyo'")
    Q(d, "set datestyle = 'German, DMY'")
    sweep("tz", d, {"stamped", "packed", "clocked"})
    sweep("tz-b", b, {"stamped", "packed", "clocked"})
    sweep("tz-new", conn(), {"stamped", "packed", "clocked"})

    # CREATE OR REPLACE FUNCTION elsewhere: old connections and new ones run the new body.
    Q(s, "create or replace function fnshare.lookup(int) returns text stable language sql as "
         "'select upper(v) || ''!'' from fnshare.t where k = $1'")
    Q(s, "create or replace function fnshare.total() returns bigint stable language sql as "
         "'select count(*) + 1000000 from fnshare.t'")
    for tag, x in (("r-a", a), ("r-b", b), ("r-new", conn())):
        sweep(tag, x, {"lookup", "rows", "total"})

    # Uncommitted replacement: only its own transaction sees it.
    Q(a, "begin")
    Q(a, "create or replace function fnshare.total() returns bigint stable language sql as 'select -1::bigint from fnshare.t limit 1'")
    sweep("u-a", a, {"total"})
    sweep("u-b", b, {"total"})
    sweep("u-new", conn(), {"total"})
    Q(a, "rollback")
    sweep("u-a2", a, {"total"})
    sweep("u-new2", conn(), {"total"})

    # ALTER TABLE of the relation the bodies read.
    Q(s, "alter table fnshare.t add column extra int default 5")
    for tag, x in (("col-a", a), ("col-b", b), ("col-new", conn())):
        sweep(tag, x, {"lookup", "wholerow", "wholerow-text", "several"})
    Q(s, "alter table fnshare.t alter column v type varchar(40)")
    Q(s, "update fnshare.t set v = 'w' || k where k < 20")
    for tag, x in (("typ-a", a), ("typ-b", b), ("typ-new", conn())):
        sweep(tag, x, {"lookup", "rows", "wholerow-text", "several", "steps", "poly-int"})
    Q(s, "alter table fnshare.t rename column v to renamed")
    for tag, x in (("ren-a", a), ("ren-b", b), ("ren-new", conn())):
        sweep(tag, x, {"lookup", "steps", "wholerow-text", "total"})
    Q(s, "alter table fnshare.t rename column renamed to v")
    Q(s, "alter table fnshare.t drop constraint t_pkey")
    Q(s, "delete from fnshare.t where k > 1500")
    Q(s, "analyze fnshare.t")
    for tag, x in (("idx-a", a), ("idx-b", b), ("idx-new", conn())):
        sweep(tag, x, {"lookup", "rows", "total", "counted"})
    Q(s, "drop table fnshare.t cascade")
    Q(s, "create table fnshare.t(k int primary key, v text, n int)")
    Q(s, "insert into fnshare.t select i, 'again' || i, 1 from generate_series(1, 50) i")
    for tag, x in (("new-a", a), ("new-b", b), ("new-new", conn())):
        sweep(tag, x, {"lookup", "rows", "total", "steps", "counted", "poly-text"})

    # Plan cache modes and prepared statements calling the bodies.
    for mode in ("force_generic_plan", "force_custom_plan", "auto"):
        d = conn()
        Q(d, f"set plan_cache_mode = {mode}")
        sweep(f"m-{mode}", d, {"lookup", "rows", "total"})
    d = conn()
    d.prepare(b"byname", b"select fnshare.lookup($1::int), fnshare.total()")
    for i in range(1, 8):
        log(f"prep {i}", show(d.exec_prepared(b"byname", [str(i).encode()])))

    log("drop", Q(s, "drop schema fnshare, fnshare_a, fnshare_b cascade"))
    for tag, x in (("gone-a", a), ("gone-new", conn())):
        sweep(tag, x, {"lookup", "total"})
    for db in held:
        db.close()
    return out


if __name__ == "__main__":
    print("\n".join(transcript(lambda: psycopg.connect(*sys.argv[1:], autocommit=True, prepare_threshold=None))))
