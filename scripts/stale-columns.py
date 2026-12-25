"""A stored expression over a column whose catalog row says another type now, or that it is dropped: an error, never an answer or a crash.

The plan of a view reads the column as the view was made for, a function's stored body writes it so. PostgreSQL finds it at the first row (CheckVarSlotCompatibility)
or as the write starts (ExecCheckPlanOutput): 42804 for another type, 42703 for a dropped column, XX000 where its planner gives up. A join that passes the column on unread
crashes PostgreSQL 19 itself.
Edits pg_attribute of its own table. Connects by the PG* environment as a superuser; `python3 stale-columns.py [part of a case]`.
With statements journaled for the next start (PGRUST_WARM_STATEMENTS): `before-restart`, a restart, `after-restart`.
"""
import sys
import time

import psycopg
from psycopg import pq

SETUP = """
drop table if exists sc_t cascade; drop table if exists sc_j, sc_into;
create table sc_t(id int primary key, n numeric, v text, k int8, m int);
insert into sc_t select g, g / 2.0, 'v' || g, g, g from generate_series(1, 200) g;
create index on sc_t(m); create table sc_j(id int); insert into sc_j select generate_series(1, 50);
create table sc_into(n numeric, v text, k int8, m int); analyze sc_t; analyze sc_j;
create view sc_w as select id, n, v, k, m from sc_t; create sequence if not exists sc_ids start 1000;
create or replace function sc_insert() returns void language sql begin atomic
  insert into sc_t values (nextval('sc_ids'), 2.5, 'two', 2, 2); end;
create or replace function sc_copy() returns void language sql begin atomic
  insert into sc_t select nextval('sc_ids'), n, v, k, m from sc_t where id < 4; end;
create or replace function sc_update() returns void language sql begin atomic
  update sc_t set n = 3.5, v = 'three', k = 3, m = 3 where id = 3; end;
create or replace function sc_conflict() returns void language sql begin atomic
  insert into sc_t values (3, 2.5, 'two', 2, 2) on conflict (id) do update set n = 4.5, v = 'c', k = 7, m = 7; end;
create or replace function sc_merge() returns void language sql begin atomic
  merge into sc_t using (values (1), (nextval('sc_ids'))) s(i) on id = s.i
  when matched then update set n = 1.25, v = 'm', k = 9, m = 9 when not matched then insert values (s.i, 1.5, 'x', 4, 4); end;
"""
INT4 = "atttypid = 23, attlen = 4, attbyval = true, attalign = 'i', attstorage = 'p'"
INT8 = "atttypid = 20, attlen = 8, attbyval = true, attalign = 'd', attstorage = 'p'"
TEXT = "atttypid = 25, attlen = -1, attbyval = false, attalign = 'i', attstorage = 'x'"
CHANGES = {
    "numeric to int": ("n", INT4), "text to int": ("v", INT4), "bigint to text": ("k", TEXT), "int to bigint": ("m", INT8),
    "int to text": ("m", TEXT), "dropped": ("n", "attisdropped = true, atttypid = 0"), "nothing": ("n", "attstattarget = null"),
}
QUERIES = {
    "all rows": "select * from sc_w",
    "one row": "select * from sc_w where id = 7",
    "one column of a row": "select {c} from sc_w where id = 7",
    "a few rows": "select {c} from sc_w where id between 5 and 9 order by id",
    "a condition": "select id from sc_w where {c}::text <> 'x'",
    "an aggregate": "select max({c}), count({c}) from sc_w",
    "a join": "select w.* from sc_w w join sc_j using (id)",
    "a join row by row": "select w.{c} from sc_j j, lateral (select * from sc_w w where w.id = j.id limit 1) w",
    "a sort": "select * from sc_w order by {c} limit 3",
    "groups": "select {c}, count(*) from sc_w group by 1",
    "distinct rows": "select distinct {c} from sc_w",
    "a window": "select {c}, row_number() over (partition by {c}) from sc_w",
    "a subquery": "select id, (select w.{c} from sc_w w where w.id = j.id) from sc_j j",
    "an insert": "insert into sc_into({c}) select {c} from sc_w",
    "an update": "update sc_w set {c} = {c} where id = 3",
    "a delete": "delete from sc_w where id = 3 returning {c}",
    "a stored insert": "select sc_insert()",
    "a stored insert of rows": "select sc_copy()",
    "a stored update": "select sc_update()",
    "a stored upsert": "select sc_conflict()",
    "a stored merge": "select sc_merge()",
    "a cursor": "declare sc_c cursor with hold for select {c} from sc_w",
}
ERRORS = ("42804", "42703", "XX000")
# How the statement was seen before its run: a program made for that must not serve the run.
BEFORE = ("explained", "explained elsewhere", "explained as prepared")
SEEN = ("all rows", "one row", "one column of a row", "a condition", "an aggregate", "a sort", "a stored insert", "an update")


def run(column, change, query, before=None):
    """The first execution's SQLSTATE and message, or "rows"; None when the server went."""
    with psycopg.connect(autocommit=True) as c:
        c.execute(SETUP)
        c.execute(f"update pg_attribute set {change} where attrelid = 'sc_t'::regclass and attname = '{column}'")
        text = query.format(c=column)
        if before:
            with psycopg.connect(autocommit=True) as other:
                by = other if before == "explained elsewhere" else c
                if before == "explained as prepared":
                    c.pgconn.exec_(b"set plan_cache_mode = force_generic_plan")
                    c.pgconn.exec_(f"prepare q as {text}".encode())
                for _ in range(3):
                    res = by.pgconn.exec_(f"explain {'execute q' if before == 'explained as prepared' else text}".encode())
                    # A dropped column stops the planner itself.
                    if res.status != pq.ExecStatus.TUPLES_OK and b"dropped" not in (res.error_field(pq.DiagnosticField.MESSAGE_PRIMARY) or b""):
                        return "EXPLAIN", res.error_message.decode()
        if before == "explained as prepared":
            # The protocol runs the very statement EXPLAIN EXECUTE planned.
            res = c.pgconn.exec_(b"execute q")
            if c.pgconn.status != pq.ConnStatus.OK:
                return None
            if res.status == pq.ExecStatus.FATAL_ERROR:
                return (res.error_field(pq.DiagnosticField.SQLSTATE) or b"").decode(), "as prepared"
        c.pgconn.prepare(b"p", text.encode())
        # A statement run again and again moves to roads of its own.
        for _ in range(8):
            res = c.pgconn.exec_prepared(b"p", [])
            if c.pgconn.status != pq.ConnStatus.OK:
                return None
            if res.status not in (pq.ExecStatus.TUPLES_OK, pq.ExecStatus.COMMAND_OK):
                field = lambda f: (res.error_field(f) or b"").decode()
                return field(pq.DiagnosticField.SQLSTATE), field(pq.DiagnosticField.MESSAGE_PRIMARY)
            if query.startswith("declare"):
                c.pgconn.exec_(b"close sc_c")
        return "rows", ""


# An index's key no one sends, read by the plan's operator. PostgreSQL compares it unchecked, for a wrong answer.
KEYS = {
    "name to text": ("nm", TEXT + ", attcollation = 950", "'n7'::name"), "int to bigint": ("m", INT8, "7"),
    "nothing, a name": ("nm", None, "'n7'::name"), "nothing, an int": ("m", None, "7"),
}
KEYED = {
    "a row": "select v from sc_kw where {c} = {x} limit 5",
    "a left join it drives": "select w.v, d.v from sc_kw w left join sc_kd d on d.id = w.did where w.{c} = {x} limit 5",
    "a join it drives": "select w.v, d.v from sc_kw w join sc_kd d on d.id = w.did where w.{c} = {x} limit 5",
    "an update": "update sc_kw set v = 'x' where {c} = {x}",
    "a delete": "delete from sc_kw where {c} = {x}",
    "an index alone": "select {c} from sc_kw where {c} >= {x} order by {c} limit 3",
    "groups of an index alone": "select {c}, count(*) from sc_kw where {c} >= {x} group by {c}",
    "a bitmap": "select /* bitmap */ v from sc_kw where {c} = {x}",
}


def keyed(column, change, query, value):
    """As `run`, by a key: its rows and its index are made after the change, so only the plan is of the old type."""
    with psycopg.connect(autocommit=True) as c:
        c.execute("drop table if exists sc_k cascade; drop table if exists sc_kd")
        c.execute("create table sc_k(id int, nm name, m int, did int, v text); create view sc_kw as select * from sc_k")
        c.execute("create table sc_kd(id int primary key, v text); insert into sc_kd select g, 'd' || g from generate_series(1, 50) g")
        if change:
            c.execute(f"update pg_attribute set {change} where attrelid = 'sc_k'::regclass and attname = '{column}'")
        c.execute("insert into sc_k select g, 'n' || g, g, g % 50 + 1, 'v' || g from generate_series(1, 3000) g")
        c.execute(f"create unique index on sc_k({column}); analyze sc_k; analyze sc_kd")
        # The join as an index's rows and a probe for each: the road of its own.
        c.execute("set enable_hashjoin = off; set enable_mergejoin = off; set enable_seqscan = off")
        if "bitmap" in query:
            c.execute("set enable_indexscan = off")
        c.pgconn.prepare(b"p", query.format(c=column, x=value).encode())
        for _ in range(8):
            res = c.pgconn.exec_prepared(b"p", [])
            if c.pgconn.status != pq.ConnStatus.OK:
                return None
            if res.status == pq.ExecStatus.FATAL_ERROR:
                return (res.error_field(pq.DiagnosticField.SQLSTATE) or b"").decode(), (res.error_field(pq.DiagnosticField.MESSAGE_PRIMARY) or b"").decode()
        return "rows", ""


def journaled(phase):
    """The statements run on the table as it was, then its column changes and the server starts again: it prepares them by itself."""
    column, change = CHANGES["numeric to int"]
    texts = [QUERIES[n].format(c=column) for n in SEEN]
    if phase == "before-restart":
        with psycopg.connect(autocommit=True) as c:
            c.execute(SETUP)
        for text in texts:
            with psycopg.connect(autocommit=True) as c:
                for _ in range(3):
                    c.pgconn.exec_params(text.encode(), [])
        with psycopg.connect(autocommit=True) as c:
            c.execute(f"update pg_attribute set {change} where attrelid = 'sc_t'::regclass and attname = '{column}'")
        return 0
    bad = 0
    for text in texts:
        with psycopg.connect(autocommit=True) as c:
            res = c.pgconn.exec_params(text.encode(), [])
            code = (res.error_field(pq.DiagnosticField.SQLSTATE) or b"").decode() if c.pgconn.status == pq.ConnStatus.OK else "the server went"
        bad += code not in ERRORS
        print("journaled:", text, "ok" if code in ERRORS else "WRONG:", code or "rows", flush=True)
    return bad


def main():
    if sys.argv[1:] in (["before-restart"], ["after-restart"]):
        sys.exit(journaled(sys.argv[1]) != 0)
    bad = 0
    for what, (column, change) in CHANGES.items():
        for name, query, before in [(n, q, None) for n, q in QUERIES.items()] + [(n, QUERIES[n], b) for b in BEFORE for n in SEEN]:
            case = f"{what}: {name}" + (f", {before}" if before else "")
            if sys.argv[1:] and not any(a in case for a in sys.argv[1:]):
                continue
            got = run(column, change, query, before)
            # The rewriter leaves a dropped column out of a stored write.
            unread = what == "dropped" and (name.startswith("a stored") or name == "an update")
            ok = got is not None and (got[0] in ERRORS or got[0] == "rows" and unread if what != "nothing" else got[0] == "rows")
            bad += not ok
            print(case, "ok" if ok else "WRONG:", "the server went" if got is None else " ".join(got), flush=True)
            for _ in range(120 if got is None else 0):
                try:
                    psycopg.connect().close()
                    break
                except psycopg.Error:
                    time.sleep(0.5)
    for what, (column, change, value) in KEYS.items():
        for name, query in KEYED.items():
            case = f"a key, {what}: {name}"
            if sys.argv[1:] and not any(a in case for a in sys.argv[1:]):
                continue
            got = keyed(column, change, query, value)
            ok = got is not None and (got[0] in ERRORS if change else got[0] == "rows")
            bad += not ok
            print(case, "ok" if ok else "WRONG:", "the server went" if got is None else " ".join(got), flush=True)
    if not bad:
        with psycopg.connect(autocommit=True) as c:
            c.execute("drop table if exists sc_k cascade; drop table if exists sc_kd")
            c.execute("drop table if exists sc_t cascade; drop table if exists sc_j, sc_into; drop sequence if exists sc_ids cascade")
    sys.exit(bad != 0)


main()
