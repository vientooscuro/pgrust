"""Sorts whose comparison runs queries of its own that sort: nested, raising, canceled, with a cursor left open.

The answers and SQLSTATEs are PostgreSQL's own; the script holds what they must be. Connects by the PG* environment as a superuser.
"""
import random

import psycopg

SETUP = """
drop schema if exists ns cascade; create schema ns; set search_path = ns;
create table small as select g as k, 't' || lpad((g * 37 % 60)::text, 3, '0') as v from generate_series(1, 60) g;
create table big as select (g * 7919) % 1000 as a, repeat(chr(97 + g % 26), 1 + g % 40) as pad, g as id from generate_series(1, 150) g;
analyze small; analyze big;
create sequence calls; create table how(what text); insert into how values ('plain');
create function slow(k int) returns int language plpgsql as $$ begin perform pg_sleep(0.05); return -k; end $$;
create function cmp(x int, y int) returns int language plpgsql as $$
declare w text; n bigint; r record; first text; c refcursor;
begin
  select what into w from ns.how;
  if w = 'fast' then return sign(y - x)::int; end if;
  n := nextval('ns.calls');
  -- a sort of its own at every comparison, by text, over more rows than one of its blocks
  select v into first from ns.small order by v desc, k limit 1 offset n % 7;
  if first is distinct from 't' || lpad((59 - n % 7)::text, 3, '0') then raise exception 'the nested sort: % at %', first, n; end if;
  if w = 'raise' and n = 40 then
    perform k from ns.small order by 1 / (k - 30), v;
  elsif w = 'caught' and n % 5 = 0 then
    begin
      perform k from ns.small order by 1 / (k - 30), v;
    exception when division_by_zero then null;
    end;
  elsif w = 'cancel' and n = 40 then
    perform k from ns.small order by ns.slow(k), v;
  elsif w = 'cursor' and n = 40 then
    c := 'left_open'; open c for select v from ns.small order by v, k;
    fetch c into first;
  elsif w = 'loop' and n % 9 = 0 then
    for r in select v from ns.small order by v desc loop exit; end loop;
  end if;
  return sign(y - x)::int;
end $$;
create function lt(int, int) returns bool language sql as 'select ns.cmp($1, $2) < 0';
create function le(int, int) returns bool language sql as 'select ns.cmp($1, $2) <= 0';
create function eq(int, int) returns bool language sql as 'select ns.cmp($1, $2) = 0';
create function ge(int, int) returns bool language sql as 'select ns.cmp($1, $2) >= 0';
create function gt(int, int) returns bool language sql as 'select ns.cmp($1, $2) > 0';
create operator <# (leftarg = int, rightarg = int, function = lt, commutator = >#);
create operator <=# (leftarg = int, rightarg = int, function = le, commutator = >=#);
create operator =# (leftarg = int, rightarg = int, function = eq, commutator = =#);
create operator >=# (leftarg = int, rightarg = int, function = ge);
create operator ># (leftarg = int, rightarg = int, function = gt);
create operator class by_query for type int using btree as
  operator 1 <#, operator 2 <=#, operator 3 =#, operator 4 >=#, operator 5 >#, function 1 cmp(int, int);
"""
ROWS = sorted(((g * 7919) % 1000 for g in range(1, 151)), reverse=True)
NESTED = "select a from big where id > %s order by a using <#"
WIDE = "select a, pad from big where id > %s order by a using <#, pad desc"
PLAIN = "select v from small where k > %s order by v, k"
PLAIN_ROWS = sorted("t%03d" % (g * 37 % 60) for g in range(1, 61))


def column(c, query, args=(0,), prepare=None):
    return [r[0] for r in c.execute(query, args, prepare=prepare).fetchall()]


def state(c, query, args=(0,), prepare=None):
    try:
        column(c, query, args, prepare)
    except psycopg.Error as e:
        return e.sqlstate
    return None


def how(c, what):
    c.execute("update how set what = %s", (what,))
    c.execute("alter sequence calls restart")


def right(c, prepare):
    """What the session sorts next is right: the plain sort at once, then the nested one."""
    assert column(c, PLAIN, prepare=prepare) == PLAIN_ROWS
    how(c, "plain")
    assert column(c, NESTED, prepare=prepare) == ROWS


def nested(c, prepare):
    how(c, "plain")
    assert column(c, NESTED, prepare=prepare) == ROWS
    assert column(c, WIDE, prepare=prepare) == ROWS
    assert c.execute("select last_value > 500 from calls").fetchone()[0], "the comparisons were made"
    how(c, "loop")
    assert column(c, NESTED, prepare=prepare) == ROWS


def raising(c, prepare):
    for query in (NESTED, WIDE):
        how(c, "raise")
        assert state(c, query, prepare=prepare) == "22012"
        right(c, prepare)
    # caught inside the comparison: the sort under it goes on
    how(c, "caught")
    assert column(c, NESTED, prepare=prepare) == ROWS and column(c, WIDE, prepare=prepare) == ROWS
    right(c, prepare)
    # caught by a savepoint of the client's
    with c.transaction():
        how(c, "raise")
        c.execute("savepoint s")
        assert state(c, NESTED, prepare=prepare) == "22012"
        c.execute("rollback to s")
        right(c, prepare)


def canceled(c, prepare):
    how(c, "cancel")
    c.execute("set statement_timeout = '400ms'")
    assert state(c, NESTED, prepare=prepare) == "57014"
    c.execute("reset statement_timeout")
    right(c, prepare)


def cursors(c, prepare):
    # one the comparison opens, read on after the sort it was opened under
    with c.transaction():
        how(c, "cursor")
        assert column(c, NESTED, prepare=prepare) == ROWS
        assert column(c, "fetch all from left_open", None) == PLAIN_ROWS[1:]
    # one of the client's, over the nested sort and over a plain one, with other sorts between its fetches
    for query, rows in ((NESTED, ROWS), (PLAIN, PLAIN_ROWS)):
        with c.transaction():
            how(c, "plain")
            c.execute(f"declare mine cursor for {query}", (0,))
            got = column(c, "fetch 7 from mine", None)
            for step in (11, 1, 25):
                assert column(c, NESTED, prepare=prepare) == ROWS and column(c, PLAIN, prepare=prepare) == PLAIN_ROWS
                got += column(c, f"fetch {step} from mine", None)
            got += column(c, "fetch all from mine", None)
            assert got == rows, query


def mixed(c, prepare):
    """In no order a road could count on."""
    r = random.Random(7)
    for _ in range(12):
        what = r.choice(["plain", "raise", "caught", "loop", "fast"])
        how(c, what)
        query = r.choice([NESTED, WIDE])
        got = state(c, query, prepare=prepare) if what == "raise" else column(c, query, prepare=prepare)
        assert got == ("22012" if what == "raise" else ROWS), what
        assert column(c, PLAIN, prepare=prepare) == PLAIN_ROWS


def main():
    with psycopg.connect(autocommit=True) as admin:
        admin.execute(SETUP)
    for scenario in (nested, raising, canceled, cursors, mixed):
        for prepare in (False, True):
            with psycopg.connect(autocommit=True) as c:
                c.execute("set search_path = ns")
                for _ in range(2):
                    scenario(c, prepare)
        print(scenario.__name__, "ok", flush=True)
    with psycopg.connect(autocommit=True) as admin:
        admin.execute("drop schema ns cascade")


main()
