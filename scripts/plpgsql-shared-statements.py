"""PL/pgSQL functions across connections: what one backend analyzed and planned, another may copy.

    plpgsql-shared-statements.py transcript <isolation> <conninfo>   must print the same on PostgreSQL and on PGRust
    plpgsql-shared-statements.py marks <conninfo>                    PGRust under PGRUST_SHARED_STATEMENTS_LOG=1 ...
    plpgsql-shared-statements.py check <server log>                  ... whose log says what each connection copied

Creates the schemas pls, pls_a, pls_b and the role pls_other and drops them at the end.
"""

import re
import sys
import time

import psycopg
from psycopg import pq

F = pq.DiagnosticField
SETUP = r"""
drop schema if exists pls, pls_a, pls_b cascade;
create schema pls; create schema pls_a; create schema pls_b;
grant usage on schema pls, pls_a, pls_b to public;
alter default privileges in schema pls grant select on tables to public;
create type pls.pocket as (value bigint, expire timestamptz, ts timestamptz);
create domain pls.small as int check (value < 100);
create table pls.t(k int primary key, v text, n int, d numeric(10,2), pt date);
insert into pls.t select i, 'v' || i, i % 7, i / 4.0, date '2024-01-01' + i from generate_series(1, 2000) i;
create table pls.w(id int primary key, note text);
create table pls_a.p(k int primary key, v text); insert into pls_a.p values (1, 'from a');
create table pls_b.p(k int primary key, v varchar(20)); insert into pls_b.p values (1, 'from b');
analyze pls.t; analyze pls_a.p; analyze pls_b.p;

-- What a statement means beyond the relations it names.
create type pls.inside as (g int, h int);
create type pls.around as (f pls.inside);
create type pls.rev as (v int);
create collation pls.coll (provider = libc, locale = 'C');
create text search configuration pls.conf (copy = simple);
create function pls.nested(p pls.around) returns int language plpgsql stable as $$ begin return ((p).f).g; end $$;
create function pls.mk(x int) returns pls.inside language sql stable as $$ select row($1, $1 * 10)::pls.inside $$;
create function pls.pick(x int) returns int language sql stable as $$ select (pls.mk($1)).g $$;
create function pls.picked(x int) returns int language plpgsql stable as $$ declare r int; begin select pls.pick(x) into r; return r; end $$;
create function pls.each(x int) returns setof pls.inside language sql stable as $$ select k, k * 10 from pls.t where k <= $1 $$;
create function pls.summed(x int) returns int language plpgsql stable as $$
declare r int; begin select sum((e).g) into r from pls.each(x) e; return r; end $$;
create function pls.collated(a text) returns bool language plpgsql stable as $$ begin return a < 'B' collate pls.coll; end $$;
create function pls.words(a text) returns tsvector language plpgsql stable as $$ begin return to_tsvector('pls.conf', a); end $$;
create function pls.tsv(a text) returns tsvector language plpgsql immutable as $$ begin return to_tsvector('pls.conf', a); end $$;
create function pls.std() returns text language sql stable return to_tsvector('pls.conf', 'running dogs')::text;
create function pls.folded() returns text language plpgsql stable as $$ begin return pls.tsv('running dogs')::text || pls.std(); end $$;
create type pls.grade as enum ('b', 'c');
create function pls.rank(a text) returns int language plpgsql immutable as $$
begin return array_position(enum_range(null::pls.grade), a::pls.grade); end $$;
create function pls.ranked() returns int language plpgsql stable as $$ begin return pls.rank('b'); end $$;
create view pls.vw as select 1 as x;
create function pls.viewed() returns int language plpgsql stable as $$ declare r int; begin select x into r from pls.vw; return r; end $$;
create operator pls.<+> (function = int4pl, leftarg = int, rightarg = int);
create function pls.combined(x int) returns int language plpgsql stable as $$ begin return x operator(pls.<+>) 3; end $$;
create table pls.src(v int); insert into pls.src values (1);
create function pls.imm() returns int language plpgsql immutable as $$ begin return (select v from pls.src); end $$;
create function pls.imm_sql() returns int language sql immutable as $$ select v from pls.src $$;
create function pls.imm_simple(x int) returns int language plpgsql stable as $$ begin return pls.imm() + x; end $$;
create function pls.imm_stmt(x int) returns int language plpgsql stable as $$
declare r int; begin select pls.imm() + k into r from pls.t where k = x; return r; end $$;
create function pls.imm_fixed() returns int language plpgsql stable as $$
declare r int; begin select pls.imm() + count(*) into r from pls.src; return r; end $$;
create function pls.imm_body(x int) returns int language sql stable as $$ select pls.imm_sql() + k from pls.t where k = $1 $$;
create function pls.imm_noarg() returns int language sql stable as $$ select pls.imm_sql() + count(*)::int from pls.src $$;
create function pls.lit() returns text language sql stable as $$ select 'now'::timestamptz::text $$;
create function pls.ordered(x int) returns text language plpgsql stable as $$
declare r text; begin
  select string_agg((e).v::text, ',' order by e) into r from (select row(i)::pls.rev as e from generate_series(1, x) i) s; return r;
end $$;
create function pls.rev_lt(pls.rev, pls.rev) returns bool language sql immutable as $$ select ($1).v > ($2).v $$;
create function pls.rev_gt(pls.rev, pls.rev) returns bool language sql immutable as $$ select ($1).v < ($2).v $$;
create function pls.rev_eq(pls.rev, pls.rev) returns bool language sql immutable as $$ select ($1).v = ($2).v $$;
create function pls.rev_cmp(pls.rev, pls.rev) returns int language sql immutable as $$ select ($2).v - ($1).v $$;
create operator pls.<<< (function = pls.rev_lt, leftarg = pls.rev, rightarg = pls.rev);
create operator pls.>>> (function = pls.rev_gt, leftarg = pls.rev, rightarg = pls.rev);
create operator pls.=== (function = pls.rev_eq, leftarg = pls.rev, rightarg = pls.rev);
create operator family pls.rev_ops using btree;
alter operator family pls.rev_ops using btree add operator 1 pls.<<< (pls.rev, pls.rev), operator 3 pls.=== (pls.rev, pls.rev),
  operator 5 pls.>>> (pls.rev, pls.rev);

create function pls.expr(n int) returns text language plpgsql stable as $$
declare a int := 0; b int := 1; t int; r text := '';
begin
  for i in 1..n loop t := a + b; a := b; b := t; if a % 2 = 0 then r := r || a || ','; end if; end loop;
  return r;
end $$;
create function pls.lookup(x int) returns text language plpgsql stable as $$
declare r text; c int;
begin
  select v into r from pls.t where k = x;
  select count(*) into c from pls.t where n = x % 7 and k <= x;
  return r || ':' || c || ':' || found;
end $$;
create function pls.pockets(h jsonb) returns text language plpgsql as $$
declare rec record; active pls.pocket[] := '{}'; need bigint; take bigint; idx int;
begin
  for rec in select x.value, x.ts, x.life from jsonb_to_recordset(h) as x(value bigint, ts timestamptz, life int)
             order by x.ts, case when x.value > 0 then 0 else 1 end loop
    active := array(select p from unnest(active) as p where p.expire >= rec.ts and p.value > 0 order by p.expire, p.ts);
    if rec.value > 0 then
      active := active || row(rec.value, rec.ts + make_interval(days => rec.life), rec.ts)::pls.pocket;
    else
      need := -rec.value; idx := 1;
      while need > 0 and idx <= coalesce(array_length(active, 1), 0) loop
        take := least((active[idx]).value, need);
        active[idx] := row((active[idx]).value - take, (active[idx]).expire, (active[idx]).ts)::pls.pocket;
        need := need - take;
        if (active[idx]).value = 0 then
          active := coalesce(active[1:idx-1], '{}') || coalesce(active[idx+1:array_length(active, 1)], '{}');
        else idx := idx + 1; end if;
      end loop;
    end if;
  end loop;
  return coalesce((select sum(p.value) from unnest(active) as p), 0) || '/' || coalesce(array_length(active, 1), 0);
end $$;
create type pls.nums as (i2 smallint, i4 int, i8 bigint, t text);
create function pls.recs(h jsonb, stop int) returns text language plpgsql as $$
declare r record; q record; s text := ''; n int := 0; o refcursor;
begin
  for r in select x.a, x.b, x.t from jsonb_to_recordset(h) as x(a int, b bigint, t timestamptz) order by x.a desc, x.b, x.t loop
    n := n + 1;
    s := s || coalesce(r.a::text, 'null') || '/' || coalesce(r.b::text, 'null') || coalesce('@' || r.t, '') || ' ';
    if n = 1 then
      select string_agg(name || ':' || is_scrollable || ':' || is_holdable || ':' || left(ltrim(statement), 6), ',' order by name) as c into q from pg_cursors;
      s := s || '[' || coalesce(q.c, '-') || '] ';
      for q in select x.a from jsonb_to_recordset(h) as x(a int) order by x.a loop s := s || coalesce(q.a, 0) || ','; end loop;
    end if;
    exit when n = stop;
  end loop;
  open o for select 1; s := s || o; close o;
  return s || ' ' || n || found || coalesce(r.a::text, 'end');
end $$;
create function pls.rescued(h jsonb) returns text language plpgsql as $$
declare r record; s text := '';
begin
  for r in select x.a from jsonb_to_recordset(h) as x(a int) order by x.a loop
    begin s := s || 10 / r.a || ' '; exception when division_by_zero then s := s || sqlerrm || ' '; end;
  end loop;
  begin
    for r in select x.a from jsonb_to_recordset(h || '[{"a":"x"}]') as x(a int) order by x.a loop s := s || r.a; end loop;
  exception when others then s := s || sqlstate || sqlerrm; end;
  return s;
end $$;
create procedure pls.commits(h jsonb) language plpgsql as $$
declare r record;
begin for r in select x.a from jsonb_to_recordset(h) as x(a int) order by x.a loop
  insert into pls.w values (5000 + r.a, 'c') on conflict (id) do update set note = pls.w.note || 'c'; commit; end loop; end $$;
create function pls.sums(a pls.nums[]) returns text language plpgsql as $$
declare x numeric; y bigint;
begin
  x := (select sum(p.i8) from unnest(a) as p);
  y := coalesce((select sum(p.i4) from unnest(a) as p where p.i4 > 1), -1);
  return coalesce(x::text, 'null') || ' ' || y || ' ' || coalesce((select sum(p.i2) from unnest(a) as p), 7);
end $$;
create function pls.sum8(a pls.nums[], low bigint) returns numeric language plpgsql as $$
begin return coalesce((select sum(p.i8) from unnest(a) as p where p.i8 >= low), 0); end $$;
create function pls.sum4(a pls.nums[]) returns bigint language plpgsql as $$
begin return coalesce((select sum(p.i4) from unnest(a) as p), 0); end $$;
create function pls.rowtype(x int) returns text language plpgsql stable as $$
declare r pls.t%rowtype; z pls.t.v%type; o record;
begin
  select * into r from pls.t where k = x;
  z := r.v || '-' || r.n;
  select r.k as a, z as b into o;
  return o.a || o.b || (o).b || r.d || coalesce(o::text, '?');
end $$;
create function pls.shapes(x int) returns text language plpgsql as $$
declare o record; s text := '';
begin
  for i in 1..x loop
    if i = 1 then select 1 as f into o; else select 2 as f, i::text as g into o; end if;
    s := s || o.f || ' ';
  end loop;
  return s || row_to_json(o);
end $$;
create function pls.retyped(x int) returns text language plpgsql as $$
declare o record; s text := '';
begin
  if x > 0 then select 1::int as f into o; else select 'text'::text as f into o; end if;
  s := s || o.f;
  return s || pg_typeof(o.f);
end $$;
create function pls.poly(a anyelement, b anyarray) returns anyelement language plpgsql stable as $$
declare r a%type;
begin r := b[1]; if r = a then return a; end if; return b[array_upper(b, 1)]; end $$;
create function pls.polytext(a anyelement) returns text language plpgsql stable as $$
begin return pg_typeof(a) || ':' || a::text || ':' || (select count(*) from pls.t where k < 4); end $$;
create function pls.pinned() returns text language plpgsql stable set search_path = pls_a as $$
declare r text; begin select v into r from p where k = 1; return r || current_schema(); end $$;
set search_path = pls_a;
create function pls.floating() returns text language plpgsql stable as $$
declare r p.v%type; begin select v into r from p where k = 1; return r || pg_typeof(r) || current_schema(); end $$;
reset search_path;
create function pls.fact(n int) returns numeric language plpgsql immutable as $$
begin if n <= 1 then return 1; end if; return n * pls.fact(n - 1); end $$;
create function pls.fib(n int) returns int language plpgsql as $$
declare a int; b int;
begin if n < 2 then return n; end if; a := pls.fib(n - 1); b := pls.fib(n - 2); return a + b; end $$;
create function pls.caught(x int) returns text language plpgsql as $$
declare s text := 'start'; c text; m text; st text;
begin
  begin
    s := s || (10 / x);
    insert into pls.w values (x, s);
    perform 1 / (x - 5);
  exception
    when division_by_zero then
      get stacked diagnostics c = pg_exception_context, m = message_text, st = returned_sqlstate;
      s := s || '|' || m || '|' || st || '|' || c;
    when unique_violation then s := s || '|dup';
  end;
  return s || '|' || (select count(*) from pls.w);
end $$;
create function pls.dyn(tab text, x int) returns text language plpgsql stable as $$
declare r text; n int;
begin
  execute format('select v from %s where k = $1', tab) into r using x;
  for n in execute 'select n from pls.t where k <= $1 order by k' using x loop r := r || n; end loop;
  return r;
end $$;
create function pls.setof(x int) returns setof text language plpgsql stable as $$
declare r record;
begin
  return query select v from pls.t where k <= x order by k;
  for r in select k, v from pls.t where k between x and x + 1 order by k loop return next r.k || r.v; end loop;
  return next 'end';
end $$;
create function pls.tab(x int) returns table(a int, b text) language plpgsql stable as $$
begin return query select k, v from pls.t where k <= x order by k; a := -1; b := 'last'; return next; end $$;
create function pls.outs(x int, out a int, out b text) language plpgsql stable as $$
begin a := x + 1; b := 'o' || x; end $$;
create function pls.cursors(x int) returns text language plpgsql stable as $$
declare c cursor (lim int) for select k, v from pls.t where k <= lim order by k; r record; s text := ''; u refcursor;
begin
  for r in c(x) loop s := s || r.v; end loop;
  open u for select n from pls.t where k = x; fetch u into r; s := s || r.n; close u;
  open c(1); fetch c into r; s := s || r.k; close c;
  return s;
end $$;
create function pls.arrays(x int) returns text language plpgsql immutable as $$
declare a int[] := '{}'; m text[][] := array[['a','b'],['c','d']]; e int; s text := '';
begin
  for i in 1..x loop a := a || i * i; a[i] := a[i] + 1; end loop;
  foreach e in array a loop s := s || e || ' '; end loop;
  return s || m[2][1] || coalesce(a[2:3]::text, '') || array_length(a, 1);
end $$;
create function pls.cased(x int) returns text language plpgsql immutable as $$
begin case x when 1, 2 then return 'low'; when 3 then return 'three'; else return case when x > 10 then 'high' else 'mid' end; end case; end $$;
create function pls.domain(x int) returns pls.small language plpgsql as $$
declare s pls.small := 1; begin s := x; return s + 1; end $$;
create function pls.clock() returns boolean language plpgsql stable as $$
declare a timestamptz := 'now'; begin return a = 'now'::timestamptz and 'today'::date = current_date; end $$;
create function pls.zone() returns text language plpgsql stable as $$
begin return '2024-01-01 00:00:00+00'::timestamptz::text || date '2024-02-03'; end $$;
create function pls.definer() returns text language plpgsql security definer as $$
begin return current_user = session_user or (select count(*) from pls.sec) > 1; end $$;
create function pls.invoker() returns text language plpgsql as $$
declare c int; begin select count(*) into c from pls.sec; return c || ':' || (select count(*) from pls.t where k < 4); end $$;
create function pls.hidden() returns int language plpgsql as $$ begin return 42; end $$;
revoke execute on function pls.hidden() from public;
create function pls.calls_hidden() returns int language plpgsql as $$ declare a int; begin a := pls.hidden() + 1; return a; end $$;
create table pls.sec(owner text, v int); insert into pls.sec values ('postgres', 1), ('pls_other', 2), ('nobody', 3);
alter table pls.sec enable row level security;
create policy own on pls.sec for select using (owner = current_user);
create function pls.writes(x int) returns text language plpgsql as $$
declare c int; r text;
begin
  insert into pls.w values (x, 'n' || x) on conflict (id) do update set note = pls.w.note || '+' returning note into r;
  update pls.w set note = note || '.' where id = x; get diagnostics c = row_count;
  select count(*) || note into r from pls.w where id = x group by note;
  delete from pls.w where id = x + 1000;
  return r || c || found;
end $$;
create function pls.fresh() returns text language plpgsql as $$
declare a int; b int;
begin select count(*) into a from pls.w; insert into pls.w values (-1, ''); select count(*) into b from pls.w; delete from pls.w where id = -1;
  return b - a || ':' || (select count(*) from pls.w) - a; end $$;
create function pls.noisy(x int) returns int language plpgsql as $$
begin raise notice 'got % and %', x, x * 2; raise warning using message = 'w' || x, detail = 'det', hint = 'h', errcode = '01234'; return x; end $$;
create function pls.trg() returns trigger language plpgsql as $$
begin new.note := tg_op || ':' || tg_table_name || ':' || coalesce(new.note, '-') || case when tg_op = 'UPDATE' then old.note else '' end; return new; end $$;
create function pls.trg_all() returns trigger language plpgsql as $$
declare c int; begin select count(*) into c from fresh_rows; raise notice 'rows %', c; return null; end $$;
create table pls.tt(id int, note text); create table pls.tt2(note text, id bigint);
create trigger a before insert or update on pls.tt for each row execute function pls.trg();
create trigger a before insert or update on pls.tt2 for each row execute function pls.trg();
create trigger b after insert on pls.tt referencing new table as fresh_rows for each statement execute function pls.trg_all();
create function pls.temps(x int) returns bigint language plpgsql as $$
begin create temp table if not exists pls_tmp(a int); insert into pls_tmp values (x); return (select sum(a) from pls_tmp); end $$;

create function pls.e_div(x int) returns int language plpgsql as $$
begin

  return 1 / x;
end $$;
create function pls.e_nested(x int) returns int language plpgsql as $$
declare r int;
begin
  r := pls.e_div(x) + 1;
  return r;
end $$;
create function pls.e_sql(x int) returns int language plpgsql as $$
declare r int;
begin
  select k / x into r from pls.t where k = 1;
  return r;
end $$;
create function pls.e_perform(x int) returns void language plpgsql as $$
begin perform pls.e_sql(x); end $$;
create function pls.e_column() returns int language plpgsql as $$
begin return (select nosuch from pls.t limit 1); end $$;
create function pls.e_table() returns int language plpgsql as $$
declare r int; begin select 1 into r from pls.nosuch; return r; end $$;
create function pls.e_syntax() returns int language plpgsql as $$
declare q text := 'selec 1'; begin execute q; return 1; end $$;
create function pls.e_strict(x int) returns int language plpgsql as $$
declare r int; begin select k into strict r from pls.t where k > x; return r; end $$;
create function pls.e_unassigned() returns int language plpgsql as $$
declare r record; begin return r.f; end $$;
create function pls.e_field(x int) returns int language plpgsql as $$
declare r record; begin select 1 as a into r; if x > 0 then return r.b; end if; return r.a; end $$;
create function pls.e_cast(x text) returns int language plpgsql as $$
declare i int; begin i := x; return i; end $$;
create function pls.e_domain() returns int language plpgsql as $$
declare s pls.small; begin s := 100 * 2; return s; end $$;
create function pls.e_raise(x int) returns int language plpgsql as $$
begin raise exception 'custom %', x using errcode = 'P0077', detail = 'd', hint = 'h', table = 't'; end $$;
create function pls.e_none() returns int language plpgsql as $$ begin perform 1; end $$;
create function pls.e_case(x int) returns int language plpgsql as $$ begin case x when 1 then return 1; end case; end $$;
create function pls.e_ambiguous(k int) returns int language plpgsql as $$
declare r int; begin select k into r from pls.t where pls.t.k = 1; return r; end $$;
create function pls.e_fold() returns int language plpgsql as $$ declare a int; begin a := 1 / 0; return a; end $$;
create function pls.e_loop() returns int language plpgsql as $$
declare r record; s int := 0; begin for r in select 1 / (k - 3) as q from pls.t order by k loop s := s + r.q; end loop; return s; end $$;
create function pls.e_stable() returns int language plpgsql stable as $$ begin insert into pls.w values (77, ''); return 1; end $$;
create function pls.e_rows() returns int language plpgsql as $$ declare a int; begin a := (select k from pls.t where k < 3); return a; end $$;
create function pls.e_assert(x int) returns int language plpgsql as $$ begin assert x > 0, 'x is ' || x; return x; end $$
"""

HISTORY = ('[{"value":120,"ts":"2024-01-01T00:00:00Z","life":90},{"value":-50,"ts":"2024-01-05T00:00:00Z","life":0},'
           '{"value":30,"ts":"2024-01-06T00:00:00Z","life":10},{"value":-75,"ts":"2024-01-07T00:00:00Z","life":0},'
           '{"value":10,"ts":"2024-03-01T00:00:00Z","life":5}]')

CALLS = [
    ("expr", "select pls.expr($1::int)", [12]),
    ("lookup", "select pls.lookup($1::int)", [30]),
    ("lookup-rows", "select string_agg(pls.lookup(k), ',') from pls.t where k <= $1::int", [9]),
    ("pockets", "select pls.pockets($1::jsonb)", [HISTORY]),
    ("pockets-null", "select pls.pockets($1::jsonb)", [None]),
    ("recs-none", "select pls.recs($1::jsonb, 99)", ["[]"]),
    ("recs-null", "select pls.recs($1::jsonb, 99)", [None]),
    ("recs-one", "select pls.recs($1::jsonb, 99)", ['[{"a":1,"b":2,"t":"2024-01-01 00:00:00+00"}]']),
    ("recs-ties", "select pls.recs($1::jsonb, 99)", ['[{"a":2,"b":1},{"a":null,"b":5},{"a":2,"b":1,"t":"2024-01-02"},{"b":4},{"a":3}]']),
    ("recs-stop", "select pls.recs($1::jsonb, 2)", ['[{"a":2,"b":1},{"a":1,"b":5},{"a":4,"b":1}]']),
    ("recs-ten", "select pls.recs($1::jsonb, 99)", ["[" + ",".join('{"a":%d,"b":%d}' % (i * 7 % 10, i) for i in range(10)) + "]"]),
    ("recs-text", "select pls.recs($1::jsonb, 99)", ['[{"a":1},{"a":"x"}]']),
    ("recs-range", "select pls.recs($1::jsonb, 99)", ['[{"a":1,"b":99999999999999999999}]']),
    ("recs-object", "select pls.recs($1::jsonb, 99)", ['{"a":1}']),
    ("recs-scalars", "select pls.recs($1::jsonb, 99)", ["[1,2]"]),
    ("rescued", "select pls.rescued($1::jsonb)", ['[{"a":5},{"a":0},{"a":2}]']),
    ("commits", "call pls.commits($1::jsonb)", ['[{"a":2},{"a":1}]']),
    ("commits-left", "select id, note from pls.w where id > $1::int order by id", [5000]),
    ("sums", "select pls.sums(array[row(1,2,$1::bigint,'x'),row(null,3,-5,null),row(4,1,null,'')]::pls.nums[])", [2**62]),
    ("sums-null", "select pls.sums(array[row(null,null,null,$1::text)]::pls.nums[])", ["x"]),
    ("sums-empty", "select pls.sums('{}'), pls.sums(null), pls.sum4('{}') + $1::int", [1]),
    ("sum8", "select pls.sum8(array[row(1,2,$1::bigint,'x'),row(null,3,$1::bigint,null),row(4,1,-7,'')]::pls.nums[], 0)", [2**63 - 1]),
    ("sum8-none", "select pls.sum8(array[row(1,2,$1::bigint,'x')]::pls.nums[], 100)", [5]),
    ("sum8-null-element", "select pls.sum8(array[row(1,2,$1::bigint,'x'), null]::pls.nums[], 0)", [5]),
    ("sum8-many", "select pls.sum8(array_agg(row(1, 2, g, 'x')::pls.nums), 3) from generate_series(1, $1::int) g", [100]),
    ("sum4", "select pls.sum4(array[row(1,2147483647,1,'x'),row(1,2147483647,1,'x'),row(1,null,1,$1::text)]::pls.nums[])", ["y"]),
    ("rowtype", "select pls.rowtype($1::int)", [5]),
    ("shapes", "select pls.shapes($1::int)", [3]),
    ("retyped-int", "select pls.retyped($1::int)", [1]),
    ("retyped-text", "select pls.retyped($1::int)", [0]),
    ("poly-int", "select pls.poly($1::int, array[1, 2, 3])", [1]),
    ("poly-text", "select pls.poly($1::text, array['x', 'y'])", ["1"]),
    ("poly-numeric", "select pls.poly($1::numeric, array[1.5, 2.50])", ["1"]),
    ("polytext-int", "select pls.polytext($1::int)", [5]),
    ("polytext-date", "select pls.polytext($1::date)", ["2024-01-05"]),
    ("pinned", "select pls.pinned() || $1::text", ["!"]),
    ("fact", "select pls.fact($1::int)", [15]),
    ("fib", "select pls.fib($1::int)", [8]),
    ("caught", "select pls.caught($1::int)", [0]),
    ("caught-late", "select pls.caught($1::int)", [5]),
    ("caught-not", "select pls.caught($1::int)", [2]),
    ("dyn", "select pls.dyn('pls.t', $1::int)", [4]),
    ("setof", "select pls.setof($1::int)", [2]),
    ("tab", "select * from pls.tab($1::int)", [2]),
    ("outs", "select * from pls.outs($1::int)", [2]),
    ("cursors", "select pls.cursors($1::int)", [3]),
    ("arrays", "select pls.arrays($1::int)", [5]),
    ("cased", "select pls.cased(1), pls.cased(3), pls.cased($1::int)", [11]),
    ("domain", "select pls.domain($1::int)", [7]),
    ("domain-fails", "select pls.domain($1::int)", [99]),
    ("clock", "select pls.clock() and $1::bool", ["t"]),
    ("zone", "select pls.zone() || $1::text", [""]),
    ("definer", "select pls.definer() || $1::text", [""]),
    ("invoker", "select pls.invoker() || $1::text", [""]),
    ("calls-hidden", "select pls.calls_hidden() + $1::int", [0]),
    ("writes", "select pls.writes($1::int)", [3]),
    ("fresh", "select pls.fresh() || $1::text", [""]),
    ("noisy", "select pls.noisy($1::int)", [3]),
    ("trigger", "insert into pls.tt values ($1::int, 'x'), (2, null) returning *", [1]),
    ("trigger-update", "update pls.tt set note = 'z' where id = $1::int returning *", [1]),
    ("trigger-other", "insert into pls.tt2 values ('y', $1::bigint) returning *", [1]),
    ("nested", "select pls.nested($1::pls.around)", ['("(1,2)")']),
    ("nested-top", "select (($1::pls.around).f).g", ['("(1,2)")']),
    ("inlined", "select pls.picked($1::int)", [1]),
    ("inlined-top", "select pls.pick($1::int)", [1]),
    ("inlined-rows", "select pls.summed($1::int)", [3]),
    ("inlined-rows-top", "select (e).g from pls.each($1::int) e order by 1", [2]),
    ("collated", "select pls.collated($1::text)", ["a"]),
    ("collated-top", "select $1::text < 'B' collate pls.coll", ["a"]),
    ("words", "select pls.words($1::text)", ["running dogs"]),
    ("words-top", "select to_tsvector($1::regconfig, 'running dogs')", ["pls.conf"]),
    ("words-folded", "select pls.folded() || $1::text", [""]),
    ("words-folded-top", "select pls.tsv('running dogs')::text || pls.std() || $1::text", [""]),
    ("ranked", "select pls.ranked() + $1::int", [0]),
    ("ranked-top", "select pls.rank('b') + $1::int", [0]),
    ("wrong-top", "select pls.imm() + $1::int", [0]),
    ("wrong-top-noarg", "select pls.imm() as a, pls.imm_sql() as b", []),
    ("wrong-where", "select k from pls.t where k = pls.imm() + $1::int", [0]),
    ("wrong-simple", "select pls.imm_simple($1::int)", [0]),
    ("wrong-stmt", "select pls.imm_stmt($1::int)", [3]),
    ("wrong-fixed", "select pls.imm_fixed() + $1::int", [0]),
    ("wrong-body", "select pls.imm_body($1::int)", [3]),
    ("wrong-noarg", "select pls.imm_noarg() + $1::int", [0]),
    ("viewed", "select pls.viewed() + $1::int", [0]),
    ("viewed-top", "select x + $1::int from pls.vw", [0]),
    ("combined", "select pls.combined($1::int)", [5]),
    ("combined-top", "select $1::int operator(pls.<+>) 3", [5]),
    ("ordered", "select pls.ordered($1::int)", [3]),
    ("ordered-top", "select string_agg((e).v::text, ',' order by e) from (select row(i)::pls.rev as e from generate_series(1, $1::int) i) s", [3]),
    ("kinds", """select j.a, array(select i from generate_series(1, 2) i), ((select row(j.a, 2)::pls.inside)).h, grouping(j.a),
        json_object('a': j.a returning jsonb), json_value('{"a": 1}'::jsonb, '$.a' returning int), coalesce(j.a, 0), greatest(j.a, 1),
        nullif(j.a, 3), j.a is distinct from 3, current_user = session_user, case j.a when 2 then 'two' end, xmlforest(j.a as x)::text
        from json_table('[1, 2, 3]'::jsonb, '$[*]' columns (a int path '$')) j where j.a > $1::int group by j.a order by 1""", [1]),
    ("e-div", "select pls.e_div($1::int)", [0]),
    ("e-nested", "select pls.e_nested($1::int)", [0]),
    ("e-sql", "select pls.e_sql($1::int)", [0]),
    ("e-perform", "select pls.e_perform($1::int)", [0]),
    ("e-column", "select pls.e_column() + $1::int", [0]),
    ("e-table", "select pls.e_table() + $1::int", [0]),
    ("e-syntax", "select pls.e_syntax() + $1::int", [0]),
    ("e-strict-many", "select pls.e_strict($1::int)", [1]),
    ("e-strict-none", "select pls.e_strict($1::int)", [5000]),
    ("e-unassigned", "select pls.e_unassigned() + $1::int", [0]),
    ("e-field-ok", "select pls.e_field($1::int)", [0]),
    ("e-field", "select pls.e_field($1::int)", [1]),
    ("e-cast", "select pls.e_cast($1::text)", ["q1"]),
    ("e-cast-ok", "select pls.e_cast($1::text)", ["17"]),
    ("e-domain", "select pls.e_domain() + $1::int", [0]),
    ("e-raise", "select pls.e_raise($1::int)", [4]),
    ("e-none", "select pls.e_none() + $1::int", [0]),
    ("e-case", "select pls.e_case($1::int)", [2]),
    ("e-ambiguous", "select pls.e_ambiguous($1::int)", [2]),
    ("e-fold", "select pls.e_fold() + $1::int", [0]),
    ("e-loop", "select pls.e_loop() + $1::int", [0]),
    ("e-stable", "select pls.e_stable() + $1::int", [0]),
    ("e-rows", "select pls.e_rows() + $1::int", [0]),
    ("e-assert", "select pls.e_assert($1::int)", [-1]),
]
QUICK = {"expr", "lookup", "pockets", "recs-ties", "sums", "sum8", "rowtype", "retyped-int", "poly-int", "polytext-int", "fact", "caught", "setof", "cursors", "invoker",
         "e-nested", "e-sql", "e-field-ok"}
READS = {n for n, s, _ in CALLS if not s.startswith(("insert", "update"))} - {
    "caught", "caught-late", "caught-not", "writes", "fresh", "e-stable", "commits"}


class Session:
    def __init__(self, conninfo, notes):
        self.db = psycopg.connect(conninfo, autocommit=True, prepare_threshold=None)
        self.c = self.db.pgconn
        self.notes = notes
        self.c.notice_handler = lambda r: notes.append(self.fields(r))
        self.Q("set default_transaction_read_only = off")

    @staticmethod
    def fields(r):
        names = ("SEVERITY", "SQLSTATE", "MESSAGE_PRIMARY", "MESSAGE_DETAIL", "MESSAGE_HINT", "CONTEXT", "STATEMENT_POSITION",
                 "INTERNAL_POSITION", "INTERNAL_QUERY", "TABLE_NAME", "CONSTRAINT_NAME", "DATATYPE_NAME")
        return {n: v.decode() for n in names if (v := r.error_field(getattr(F, n)))}

    def show(self, r):
        if r.status in (pq.ExecStatus.COMMAND_OK, pq.ExecStatus.TUPLES_OK):
            rows = [[(r.get_value(i, j) or b"NULL").decode() for j in range(r.nfields)] for i in range(r.ntuples)]
            out = ([(r.ftype(j), r.fmod(j)) for j in range(r.nfields) if r.ftype(j) < 16384], rows) if r.nfields else rows
        else:
            out = "ERR " + repr(self.fields(r))
        notes, self.notes[:] = list(self.notes), []
        return f"{out} {notes}" if notes else out

    def Q(self, s):
        return self.show(self.c.exec_(s.encode()))

    def P(self, s, a=()):
        return self.show(self.c.exec_params(s.encode(), [None if x is None else str(x).encode() for x in a]))

    def close(self):
        self.db.close()


def setup(s):
    s.Q("drop schema if exists pls, pls_a, pls_b cascade")
    s.Q("drop role if exists pls_other")
    s.Q("create role pls_other")
    bad = []
    # Bodies hold semicolons: a statement ends at a line's end outside $$.
    for stmt in re.findall(r"(?:[^$;]|\$\$.*?\$\$)+", SETUP, re.S):
        if stmt.strip():
            r = s.Q(stmt)
            if r != [] and not str(r).startswith("[] "):
                bad.append((stmt.strip()[:60], r))
    return bad


def transcript(conninfo, isolation):
    out = []
    held = []

    def log(k, v):
        out.append(f"{k}: {v}")

    def conn():
        x = Session(conninfo, [])
        held.append(x)
        x.Q(f"set default_transaction_isolation = '{isolation}'")
        return x

    s = conn()
    for b in setup(s):
        log("setup", b)

    def sweep(tag, x, only=None, block=False):
        for name, sql, args in CALLS:
            if only is None or name in only:
                if block:
                    x.Q("begin")
                log(f"{tag} {name}", x.P(sql, args))
                if block:
                    x.Q("rollback")

    def discard(x):
        x.Q("discard all")
        x.Q(f"set default_transaction_isolation = '{isolation}'")

    # A builds and publishes; B, C and D come to a warm server, D inside one block each.
    a = conn()
    sweep("a1", a)
    sweep("a2", a)
    b = conn()
    sweep("b1", b)
    discard(b)
    sweep("b-discard", b)
    discard(b)
    sweep("b-discard2", b)
    d = conn()
    sweep("d", d, READS, block=True)
    # Many calls on one connection: custom plans, then the generic one.
    for i in range(1, 9):
        log(f"many {i}", (b.P("select pls.lookup($1::int)", [i]), b.P("select pls.fib($1::int)", [i])))

    # The session's search path names what the bodies read, a SET clause pins it.
    for tag, path in (("pa", "pls_a"), ("pb", "pls_b"), ("pa2", "pls_a")):
        x = conn()
        x.Q(f"set search_path = {path}")
        b.Q(f"set search_path = {path}")
        for y, w in ((x, "new"), (b, "old")):
            log(f"{tag} {w} floating", y.P("select pls.floating() || $1::text", ["?"]))
            log(f"{tag} {w} pinned", y.P("select pls.pinned() || $1::text", ["?"]))
    b.Q("reset search_path")
    log("pn floating", b.P("select pls.floating() || $1::text", ["?"]))

    # Roles and row security; SECURITY DEFINER; an EXECUTE right given and taken back between calls.
    x, y = conn(), conn()
    x.Q("set role pls_other")
    sec = {"definer", "invoker", "calls-hidden", "lookup"}
    sweep("role", x, sec)
    sweep("owner", y, sec)
    y.Q("set role pls_other")
    sweep("owner-then-role", y, sec)
    y.Q("reset role")
    sweep("role-then-owner", y, sec)
    s.Q("grant execute on function pls.hidden() to pls_other")
    sweep("granted", x, sec)
    s.Q("revoke execute on function pls.hidden() from pls_other")
    sweep("revoked", x, sec)
    s.Q("alter table pls.sec disable row level security")
    sweep("no-rls", x, sec)
    s.Q("alter table pls.sec enable row level security")
    sweep("rls", x, sec)
    s.Q("alter function pls.definer() owner to pls_other")
    s.Q("grant create on schema pls to pls_other")
    sweep("definer-owner", conn(), sec)
    sweep("definer-owner-old", y, sec)

    # The same of what the engine itself runs, on plans that ran before; a role taken over a plan another one ran.
    built = {"pockets", "recs-one", "recs-none", "sums", "sum8", "sums-empty"}
    x, y = conn(), conn()
    x.Q("set role pls_other")
    for f in ("unnest(anyarray)", "sum(bigint)", "jsonb_to_recordset(jsonb)", "int4gt(int, int)"):
        for z in (x, y):
            sweep(f"{f} before", z, built)
        s.Q(f"revoke execute on function {f} from public")
        sweep(f"{f} revoked", x, built)
        sweep(f"{f} revoked owner", y, built)
        y.Q("set role pls_other")
        sweep(f"{f} revoked role", y, built)
        y.Q("reset role")
        sweep(f"{f} revoked reset", y, built)
        s.Q(f"grant execute on function {f} to public")
        sweep(f"{f} granted", x, built)

    # Settings the analysis, the plans and the literals read.
    x = conn()
    for stmt in ("set timezone = 'Asia/Tokyo'", "set datestyle = 'German, DMY'", "set enable_indexscan = off"):
        x.Q(stmt)
        sweep("set", x, QUICK | {"zone", "clock"})
        sweep("set-other", b, {"zone"})
    x.Q("reset all")
    sweep("reset", x, QUICK | {"zone"})
    for mode in ("force_generic_plan", "force_custom_plan"):
        x.Q(f"set plan_cache_mode = {mode}")
        sweep(mode, x, QUICK)

    # A temporary table takes the name of a permanent one; a function makes its own.
    x = conn()
    x.Q("set search_path = pls_a")
    log("temp before", x.P("select pls.floating() || $1::text", ["?"]))
    x.Q("create temp table p(k int, v text)")
    x.Q("insert into p values (1, 'temp')")
    log("temp after", x.P("select pls.floating() || $1::text", ["?"]))
    log("temp own", [x.P("select pls.temps($1::int)", [i]) for i in (1, 2, 3)])
    x2 = conn()
    x2.Q("set search_path = pls_a")
    log("temp elsewhere", x2.P("select pls.floating() || $1::text", ["?"]))
    log("temp own elsewhere", x2.P("select pls.temps($1::int)", [5]))
    discard(x)
    log("temp discarded", x.P("select pls.temps($1::int)", [7]))

    def everywhere(tag, only=QUICK):
        sweep(f"{tag} old", a, only)
        discard(b)
        sweep(f"{tag} discarded", b, only)
        z = conn()
        sweep(f"{tag} new", z, only)

    # CREATE OR REPLACE, committed and not.
    s.Q("create or replace function pls.lookup(x int) returns text language plpgsql stable as $$ declare r text; "
        "begin select upper(v) into r from pls.t where k = x; return r || '!'; end $$")
    s.Q("create or replace function pls.e_div(x int) returns int language plpgsql as $$ begin return 10 / x; end $$")
    everywhere("replaced")
    a.Q("begin")
    a.Q("create or replace function pls.fact(n int) returns numeric language plpgsql immutable as $$ begin return -1; end $$")
    sweep("uncommitted own", a, {"fact"})
    sweep("uncommitted other", b, {"fact"})
    sweep("uncommitted new", conn(), {"fact"})
    a.Q("rollback")
    everywhere("rolled back", {"fact"})

    # What the statements mean changes while their text, their relations and their types' OIDs stay.
    def meaning(tag, only, *ddl):
        for x in (conn(), conn()):
            for _ in range(8):
                sweep(f"{tag} before", x, only)
        for q in ddl:
            log(tag, s.Q(q))
        everywhere(tag, only)

    meaning("attributes swapped", {"nested", "nested-top", "inlined", "inlined-top", "inlined-rows", "inlined-rows-top"},
            "alter type pls.inside rename attribute g to x", "alter type pls.inside rename attribute h to g")
    meaning("collation made anew", {"collated", "collated-top"}, "drop collation pls.coll", "create collation pls.coll (provider = icu, locale = 'en')")
    meaning("label added", {"ranked", "ranked-top"}, "alter type pls.grade add value 'a' before 'b'")
    meaning("words mapped", {"words", "words-top", "words-folded", "words-folded-top"}, "alter text search configuration pls.conf alter mapping for asciiword with english_stem")
    # A function marked immutable reads a table: PostgreSQL asks it at every planning and keeps the answer as long as the plan.
    wrong = {n for n, _, _ in CALLS if n.startswith("wrong")}
    meaning("rows changed", wrong, "update pls.src set v = v + 1")
    x = conn()
    log("prepare", x.c.prepare(b"wrong", b"select pls.imm() + $1::int").status)
    x.Q("prepare wrong_sql(int) as select pls.imm() + k from pls.t where k = $1")
    x.Q("prepare wrong_noarg as select pls.imm() + 1")
    for i in range(9):
        s.Q("update pls.src set v = v + 1")
        sweep(f"rows moving {i}", x, wrong)
        log(f"rows moving {i} named", x.show(x.c.exec_prepared(b"wrong", [b"0"])))
        log(f"rows moving {i} prepared", (x.Q("execute wrong_sql(1)"), x.Q("execute wrong_noarg"), x.Q("select pls.imm() + 2")))
    # A literal of an inlined body reads the clock at every planning too.
    seen = []
    for _ in range(4):
        seen.append(str(x.P("select pls.lit()")))
        time.sleep(0.005)
    log("clock moving", len(set(seen)))
    meaning("view replaced", {"viewed", "viewed-top"}, "create or replace view pls.vw as select 2 as x")
    meaning("operator made anew", {"combined", "combined-top"},
            "drop operator pls.<+> (int, int)", "create operator pls.<+> (function = int4mul, leftarg = int, rightarg = int)")
    meaning("order made default", {"ordered", "ordered-top"},
            "create operator class pls.rev_ops default for type pls.rev using btree family pls.rev_ops as function 1 pls.rev_cmp(pls.rev, pls.rev)")

    # The relation, its columns' types and its statistics.
    s.Q("alter table pls.t add column extra int default 5")
    everywhere("column added")
    s.Q("alter table pls.t alter column v type varchar(40)")
    s.Q("alter table pls.t alter column n type bigint")
    everywhere("column types")
    s.Q("alter table pls.t drop column d")
    everywhere("column dropped")
    s.Q("alter table pls.t add column d numeric default 1.5")
    s.Q("alter table pls.t rename column v to renamed")
    everywhere("column renamed")
    s.Q("alter table pls.t rename column renamed to v")
    s.Q("alter table pls.t drop constraint t_pkey")
    s.Q("delete from pls.t where k > 1500")
    s.Q("analyze pls.t")
    everywhere("index and rows gone")
    s.Q("alter type pls.pocket add attribute extra int")
    s.Q("alter type pls.nums add attribute more int")
    everywhere("type attribute", {"pockets", "sums", "sum8"})
    s.Q("alter type pls.pocket drop attribute extra")
    everywhere("type attribute dropped", {"pockets"})
    s.Q("alter domain pls.small drop constraint small_check")
    everywhere("domain free", {"domain", "domain-fails", "e-domain"})
    s.Q("alter domain pls.small add constraint tiny check (value < 5)")
    everywhere("domain tiny", {"domain", "domain-fails", "e-domain"})
    s.Q("drop table pls.t cascade")
    everywhere("table dropped")
    s.Q("create table pls.t(k int primary key, v text, n int, d numeric, pt date)")
    s.Q("insert into pls.t select i, 'again' || i, 1, i, current_date from generate_series(1, 50) i")
    everywhere("table made anew")
    s.Q("drop function pls.fib(int)")
    s.Q("drop function pls.fact(int)")
    everywhere("function dropped", {"fib", "fact"})
    s.Q("create function pls.fact(n int) returns text language plpgsql as $$ begin return 'new' || n; end $$")
    everywhere("function made anew", {"fact"})

    log("drop", s.Q("drop schema pls, pls_a, pls_b cascade"))
    sweep("gone", a, {"expr", "lookup"})
    for x in held:
        x.close()
    t = Session(conninfo, [])
    log("role", t.Q("drop role pls_other"))
    t.close()
    # OIDs of what the run created differ between servers.
    return [re.sub(r"\b(function|type|relation) \d{5,}", r"\1 OID", line) for line in out]


# What each marked connection did: "own" analyzed everything itself and published it, "copied" analyzed nothing, "planned"
# took every statement the connection before it published, "part" analyzed something, "private" neither copied nor published. A statement that runs
# plans of its arguments shares its analysis; its plan without them, once the process has built enough of the others.
EXPECT = {
    "warm-1": ("own", "nothing is published yet"),
    "second": ("planned", "a second connection takes what the first one published"),
    "literals": ("own", "a body with typed '{}' constants and records"),
    "literals-2": ("planned", "none of its statements stays private"),
    "discard": ("more", "each DISCARD ALL takes it again"),
    "replaced": ("own", "CREATE OR REPLACE FUNCTION"),
    "replaced-2": ("planned", "the new body is published"),
    "altered": ("part", "ALTER TABLE: the statement that reads it"),
    "altered-2": ("copied", "published after ALTER TABLE"),
    "analyzed": ("part", "ANALYZE: the statement that reads the table"),
    "analyzed-2": ("copied", "published after ANALYZE"),
    "dropped": ("own", "DROP FUNCTION of another function"),
    "dropped-2": ("copied", "published after DROP FUNCTION"),
    "role": ("own", "another role"),
    "role-2": ("planned", "the same other role"),
    "path": ("own", "another search_path"),
    "setting": ("own", "a planner setting"),
    "temp": ("private", "a session with a temporary schema"),
    "poly": ("own", "a polymorphic function's first argument type"),
    "poly-2": ("copied", "the same argument type"),
    "poly-other": ("own", "another argument type"),
}


def marks(conninfo):
    s = Session(conninfo, [])
    bad = setup(s)
    assert not bad, bad

    def one(label, pre=(), calls=("select pls.lookup(3), pls.expr(9)",), again=0):
        x = Session(conninfo, [])
        for p in pre:
            x.Q(p)
        for _ in range(1 + again):
            for q in calls:
                r = x.Q(q)
                assert not str(r).startswith("ERR"), (label, r)
            if again:
                x.Q("discard all")
        x.Q(f"do $$ begin raise log 'plpgsql mark {label}'; end $$")
        pid = x.c.backend_pid
        x.close()
        while "[]" not in str(s.P("select 1 from pg_stat_activity where pid = $1::int", [pid])[1]):
            time.sleep(0.02)
        time.sleep(0.1)

    one("warm-1")
    one("second")
    pockets = (f"select pls.pockets('{HISTORY}')",)
    one("literals", calls=pockets)
    one("literals-2", calls=pockets)
    one("discard", again=5)
    s.Q("create or replace function pls.lookup(x int) returns text language plpgsql stable as $$ declare r text; "
        "begin select v into r from pls.t where k = x; return r; end $$")
    one("replaced")
    one("replaced-2")
    look = ("select pls.lookup(3)",)
    s.Q("alter table pls.t add column more int")
    one("altered", calls=look)
    one("altered-2", calls=look)
    s.Q("delete from pls.t where k > 1000")
    s.Q("analyze pls.t")
    one("analyzed", calls=look)
    one("analyzed-2", calls=look)
    s.Q("drop function pls.e_none()")
    one("dropped", calls=look)
    one("dropped-2", calls=look)
    one("role", pre=("set role pls_other",))
    one("role-2", pre=("set role pls_other",))
    one("path", pre=("set search_path = pls_a",))
    one("setting", pre=("set enable_seqscan = off",))
    one("temp", pre=("create temp table tmp_any(a int)",))
    one("poly", calls=("select pls.polytext(5)",))
    one("poly-2", calls=("select pls.polytext(5)",))
    one("poly-other", calls=("select pls.polytext(date '2024-01-05')",))
    s.Q("drop schema pls, pls_a, pls_b cascade")
    s.Q("drop role pls_other")
    s.close()


def check(path):
    label, got = None, {}
    for line in open(path, errors="replace"):
        if m := re.search(r"plpgsql mark (\S+)$", line.rstrip()):
            label = m[1]
        elif label and "shared statements:" in line:
            n = {k: int(v) for k, v in re.findall(r"(\w+)=(\d+)", line)}
            got[label], label = (n["function_source_hits"], n["function_plan_hits"], n["function_published"] + n["source_published"], n["ineligible"]), None
    failed, before = 0, 0
    for name, (want, why) in EXPECT.items():
        src, plan, published, private = got.get(name, (-1, -1, -1, -1))
        base = got.get("second", (0, 0))
        ok = {
            "own": src == plan == 0 and published > 0,
            "copied": src > 0 and published == 0,
            "planned": src == before > 0 and plan > 0 and published == private == 0,
            "more": src >= 5 * base[0] > 0 and plan >= 5 * base[1] > 0,
            "part": published > 0,
            "private": src == plan == published == 0,
        }[want]
        failed, before = failed + (not ok), published
        print(f"{'ok  ' if ok else 'FAIL'} {name:11} analyses {src:3} plans {plan:3} published {published:3}  {why}")
    return failed


if __name__ == "__main__":
    if sys.argv[1] == "transcript":
        print("\n".join(transcript(sys.argv[3], sys.argv[2])))
    elif sys.argv[1] == "marks":
        marks(sys.argv[2])
    else:
        sys.exit(1 if check(sys.argv[2]) else 0)
