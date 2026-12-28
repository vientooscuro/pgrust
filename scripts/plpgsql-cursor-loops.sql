-- PL/pgSQL loops over cursors and the simple expressions in them: every FETCH direction after a run of forward ones,
-- WHERE CURRENT OF, errors, subtransactions, commits, settings and rowtypes between fetches. The output is PostgreSQL 19's:
--   psql -X -a -f scripts/plpgsql-cursor-loops.sql <an empty database>
\set VERBOSITY default
\pset null '<null>'
set client_min_messages = notice;
create table ct(id int primary key, a int, t text, f float8);
insert into ct select i, i % 7, 'row ' || i || repeat('x', i % 40), i / 3.0 from generate_series(1, 300) i;
insert into ct values (301, null, null, null);
analyze ct;
-- every direction after a run of forward fetches
create function dirs(n int) returns setof text language plpgsql as $$
declare c cursor for select id, a from ct; x int; y int; r record; dir text;
begin
  open c;
  for i in 1..n loop fetch c into x, y; end loop;
  return next format('at %s %s %s', x, y, found);
  fetch prior from c into x, y; return next format('prior %s %s %s', x, y, found);
  fetch next from c into x, y; return next format('next %s %s %s', x, y, found);
  fetch relative 0 from c into x, y; return next format('rel0 %s %s %s', x, y, found);
  fetch relative -3 from c into x, y; return next format('rel-3 %s %s %s', x, y, found);
  fetch relative 5 from c into x, y; return next format('rel5 %s %s %s', x, y, found);
  move forward 4 from c; get diagnostics x = row_count; return next format('move4 %s %s', x, found);
  fetch c into r; return next format('rec %s %s', r, found);
  fetch absolute 2 from c into r; return next format('abs2 %s %s', r, found);
  fetch c into r; return next format('rec %s %s', r, found);
  fetch last from c into r; return next format('last %s %s', r, found);
  fetch c into r; return next format('past %s %s', r, found);
  fetch prior from c into r; return next format('back %s %s', r, found);
  fetch first from c into r; return next format('first %s %s', r, found);
  for i in 1..5 loop fetch c into r; end loop; return next format('rec %s', r);
  move backward all from c; get diagnostics x = row_count; return next format('back all %s %s', x, found);
  fetch c into r; return next format('rec %s', r);
  close c;
end $$;
select dirs(1) except all select dirs(1);
select * from dirs(1); select * from dirs(2); select * from dirs(3); select * from dirs(40); select * from dirs(130); select * from dirs(301); select * from dirs(302); select * from dirs(310);
-- update where current of after ahead reads, own later writes unseen
create function upd() returns bigint language plpgsql as $$
declare c cursor for select id, a from ct where id <= 200; x int; y int; n bigint := 0;
begin
  open c;
  loop
    fetch c into x, y; exit when not found;
    update ct set a = -x where current of c;
    if x % 50 = 0 then update ct set a = 1000 where id = x + 3; insert into ct values (x + 1000, 0, 'new', 0); end if;
    n := n + y;
    if x = 120 then fetch prior from c into x, y; n := n + y * 1000; update ct set f = 77 where current of c; fetch next from c into x, y; end if;
  end loop;
  close c; return n;
end $$;
begin; select upd(); select count(*), sum(a), count(f), max(id) from ct; select id, a, f from ct where f = 77 or id in (53, 103, 153, 203) order by id; rollback;
begin; delete from ct where id = 5;
do $$ declare c cursor for select * from ct; r ct; n int := 0; begin open c; loop fetch c into r; exit when not found; n := n + 1; if n % 3 = 0 then delete from ct where current of c; end if; end loop; raise notice '% %', n, (select count(*) from ct); end $$; rollback;
-- an error at its own fetch, caught, the cursor gone
create function errs(k int) returns text language plpgsql as $$
declare c cursor for select 100 / (id - k) as q, id from ct; x int; y int; n int := 0; s text := '';
begin
  open c;
  begin
    loop fetch c into x, y; exit when not found; n := n + 1; end loop;
  exception when division_by_zero then s := format('caught after %s at %s', n, y); end;
  begin fetch c into x, y; s := s || format(' then %s %s', x, y); exception when others then s := s || ' then ' || sqlerrm; end;
  return s;
end $$;
select errs(1), errs(2), errs(3), errs(17), errs(100), errs(1000);
-- stops before the failing row
do $$ declare c cursor for select 100 / (id - 20) as q from ct; x int; begin open c; for i in 1..19 loop fetch c into x; end loop; raise notice 'ok %', x; close c; end $$;
-- subtransactions
create function subx() returns text language plpgsql as $$
declare c cursor for select id from ct; d refcursor; x int; s text := '';
begin
  open c;
  for i in 1..10 loop
    begin fetch c into x; s := s || x || ' '; if i % 3 = 0 then raise exception 'boom'; end if;
    exception when raise_exception then s := s || '! '; end;
  end loop;
  begin
    open d for select id from ct order by id desc; fetch d into x; s := s || x; raise exception 'boom';
  exception when raise_exception then s := s || ' d'; end;
  begin fetch d into x; s := s || x; exception when others then s := s || ' ' || sqlerrm; end;
  fetch c into x; return s || ' ' || x;
end $$;
select subx();
-- refcursor between functions, the settings between fetches
create function opn(r refcursor) returns refcursor language plpgsql as $$ begin open r for select id, f, f::text as ft, t from ct order by id; return r; end $$;
create function nxt(r refcursor) returns text language plpgsql as $$ declare a record; begin fetch r into a; return a::text; end $$;
begin; select opn('rc'); select nxt('rc'), nxt('rc'), nxt('rc'), nxt('rc'), nxt('rc'), nxt('rc'), nxt('rc');
set extra_float_digits = -10; select nxt('rc'), nxt('rc'), nxt('rc'), nxt('rc'), nxt('rc');
set extra_float_digits = 1; select nxt('rc'), nxt('rc'), nxt('rc'), nxt('rc'), nxt('rc');
fetch 3 from rc; fetch backward 2 from rc; select nxt('rc'); fetch all from rc \g /dev/null
select nxt('rc'); fetch backward 1 from rc; commit;
-- volatile and stable functions run at their fetch
create sequence cs;
create function noisy(i int) returns int language plpgsql immutable as $$ begin if i % 4 = 0 then raise notice 'noisy %', i; end if; return i; end $$;
do $$ declare c cursor for select nextval('cs') n, id from ct; d cursor for select noisy(id) from ct where id < 9; x int; y int;
begin open c; for i in 1..6 loop fetch c into x, y; raise notice '% % %', x, y, (select last_value from cs); end loop; close c;
open d; loop fetch d into x; exit when not found; raise notice 'got %', x; end loop; end $$;
-- commit in loops: held cursors
create table log(i int, t text);
create procedure held() language plpgsql as $$
declare c cursor for select id, t from ct where id <= 100; r record; n int := 0;
begin
  for r in c loop n := n + 1; if n in (1, 5, 40) then insert into log values (r.id, r.t); commit; end if; end loop;
  insert into log values (n, 'all');
  for r in select id, t from ct where id <= 100 loop n := n + 1; if r.id in (3, 20, 77) then insert into log values (r.id, r.t); commit; end if; end loop;
  insert into log values (n, 'all');
  for r in c loop if r.id = 30 then rollback; insert into log values (30, 'rb'); elsif r.id = 60 then commit; end if; end loop;
  exception when others then null;
end $$;
create procedure held2() language plpgsql as $$
declare c cursor for select id, t from ct where id <= 100; r record; n int := 0; s bigint := 0;
begin
  for r in c loop n := n + 1; s := s + r.id; if n in (1, 5, 40) then insert into log values (r.id, r.t); commit; end if; end loop;
  insert into log values (s, 'all');
  for r in select id, t from ct where id <= 100 loop n := n + 1; s := s + r.id; if r.id in (3, 20, 77) then insert into log values (r.id, r.t); commit; end if; end loop;
  insert into log values (s, 'all');
end $$;
call held2(); select * from log;
begin; declare h cursor with hold for select id, t from ct; fetch 3 from h; fetch h; fetch h; commit; fetch 2 from h; fetch backward 4 from h; close h;
begin; declare h scroll cursor for select id, a from ct; fetch h; fetch h; fetch h; fetch backward h; fetch 4 from h; move 100 from h; fetch h; move backward all from h; fetch h; fetch last from h; fetch absolute -5 from h; fetch relative 0 from h; update ct set a = 5 where current of h returning id; rollback;
begin; declare h no scroll cursor for select id, a from ct; fetch h; fetch h; fetch h; fetch h; update ct set a = 5 where current of h returning id; fetch backward h; rollback;
-- targets that need more than a move
create domain pos as int check (value < 250);
do $$ declare c cursor for select id, a, t from ct; x bigint; y pos; z varchar(6); n int := 0; w int not null := 0;
begin open c; loop begin fetch c into x, y, z; exit when not found; n := n + 1; exception when others then raise notice '% % %', n, sqlstate, sqlerrm; exit; end; end loop; raise notice '% % % %', x, y, z, n; close c;
open c; begin loop fetch c into x, w; exit when not found; end loop; exception when others then raise notice '% %', x, sqlerrm; end; close c;
open c; for i in 1..5 loop fetch c into x; end loop; raise notice '% %', x, z; fetch c into x, y, z, w; end $$;
do $$ declare c cursor for select id, t, a from ct; r record; q ct; p record; s text := ''; begin open c; for i in 1..20 loop fetch c into r; if i = 10 then r := row(1, 2); s := s || r::text; elsif i = 12 then r.t := 'mine'; p := r; end if; end loop; raise notice '% % %', r, p, s; r := null; fetch c into r; raise notice '%', r.id; loop fetch c into r; exit when not found; end loop; raise notice '% %', r, r.id; end $$;
-- arguments, sorts, joins, limits, functions
do $$ declare c cursor (lo int, hi int) for select id, t from ct where id between lo and hi; s cursor for select a, id from ct order by a desc nulls last, id; j cursor for select x.id, y.t from ct x join ct y on y.id = x.id + 1; l cursor for select id from ct limit 70 offset 3; g cursor for select i, i * i from generate_series(1, 100) i;
r record; n int; k bigint;
begin
  open c(10, 90); n := 0; k := 0; loop fetch c into r; exit when not found; n := n + 1; k := k + r.id; end loop; raise notice 'c % %', n, k; fetch prior from c into r; raise notice 'c %', r; close c;
  open s; n := 0; k := 0; loop fetch s into r; exit when not found; n := n + 1; k := k * 3 % 1000003 + r.id; end loop; raise notice 's % %', n, k; fetch prior from s into r; raise notice 's %', r; fetch relative -100 from s into r; raise notice 's %', r; close s;
  open j; n := 0; k := 0; loop fetch j into r; exit when not found; n := n + 1; k := k + r.id * length(r.t); end loop; raise notice 'j % %', n, k; close j;
  open l; n := 0; k := 0; loop fetch l into r; exit when not found; n := n + 1; k := k + r.id; end loop; raise notice 'l % %', n, k; fetch prior from l into r; raise notice 'l %', r; close l;
  open g; n := 0; k := 0; loop fetch g into r; exit when not found; n := n + 1; k := k + r.i; end loop; raise notice 'g % %', n, k; fetch prior from g into r; raise notice 'g %', r; close g;
  open j; for i in 1..10 loop fetch j into r; end loop; fetch prior from j into r;
end $$;
-- a sort's rows are stored as they go by, past work_mem too; an Append; loops inside loops; the clock and settings at a fetch
set work_mem = '64kB';
create table cw as select i, md5(i::text) t from generate_series(1, 6000) i;
analyze cw;
do $$ declare s cursor for select i, t from cw order by t, i; r record; h bigint := 0; n int := 0; m int := 0; begin
  open s; loop fetch s into r; exit when not found; n := n + 1; h := (h * 31 + r.i) % 1000000007; if n = 1500 or n = 4000 then for k in 1..70 loop fetch prior from s into r; h := (h * 31 + r.i) % 1000000007; end loop; for k in 1..70 loop fetch s into r; h := (h * 31 + r.i) % 1000000007; end loop; end if; end loop;
  raise notice '% %', n, h; fetch prior from s into r; raise notice '%', r; fetch relative -2000 from s into r; raise notice '%', r; fetch s into r; raise notice '%', r;
  move absolute 10 from s; for k in 1..300 loop fetch s into r; end loop; raise notice '%', r; fetch first from s into r; raise notice '%', r; close s; end $$;
reset work_mem;
do $$ declare u cursor for select id, t from ct where id < 90 union all select i, t from cw where i < 120; r record; q record; n int := 0; k bigint := 0; begin
  open u; loop fetch u into r; exit when not found; n := n + 1; k := k + r.id * n; if n % 50 = 0 then fetch prior from u into r; k := k + r.id; fetch u into r; end if; end loop; raise notice '% %', n, k; close u;
  n := 0; for r in select id from ct where id < 30 loop for q in select id, a from ct where id <= r.id + 20 loop n := n + q.id; exit when q.id > r.id + 15; continue when q.a = 3; n := n + r.id; end loop; end loop; raise notice '%', n; end $$;
do $$ declare c cursor for select id, date '2024-02-03' + id as d, (date '2024-02-03' + id)::text as t, current_setting('application_name') as n from ct; r record; begin
  open c; for i in 1..40 loop fetch c into r; if i % 10 = 0 then perform set_config('datestyle', case i when 10 then 'German' when 20 then 'SQL, DMY' else 'ISO' end, true), set_config('application_name', 'a' || i, true); raise notice '% %', r.t, r.n; fetch c into r; raise notice '% %', r.t, r.n; end if; end loop; end $$;
create type cen as enum ('x', 'y'); create table ce as select i, (case when i % 2 = 0 then 'x' else 'y' end)::cen e, array[i, i + 1] a, case when i % 5 > 0 then i end n from generate_series(1, 150) i;
do $$ declare c cursor for select e, a, n from ce; e cen; a int[]; n int; r record; s text := ''; k int := 0; begin
  open c; loop fetch c into e, a, n; exit when not found; k := k + 1; if k % 30 = 0 then s := s || e || a::text || coalesce(n, -1); end if; end loop; close c; raise notice '%', s;
  open c; loop fetch c into r; exit when not found; k := k + coalesce(r.n, 0) + r.a[2]; end loop; close c; raise notice '%', k; end $$;
drop table cw, ce; drop type cen;
-- a FOR loop reads 10 rows, then 50 at a time: an error in a batch comes before the body sees any row of it
create function batch(k int, stop int, dyn bool) returns text language plpgsql as $$ declare r record; q int; n int := 0; begin
  if dyn then for r in execute format('select 100 / (id - %s) q from ct where id < 400', k) loop n := n + 1; exit when n = stop; end loop;
  elsif stop < 0 then for q in select 100 / (id - k) from ct loop n := n + 1; end loop;
  else for r in select 100 / (id - k) q from ct loop n := n + 1; exit when n = stop; end loop; end if; return 'ok ' || n;
  exception when others then return sqlerrm || ' ' || n; end $$;
select k, stop, batch(k, stop, false), batch(k, stop, true) from unnest(array[5, 11, 40, 60, 61, 110, 200]) k, unnest(array[-1, 0, 3, 10, 30, 60]) stop order by 1, 2;
-- a recursion that never ends gives the rows a FETCH asks for, and no more are asked of it
set statement_timeout = '20s';
do $$ declare c cursor for with recursive t(n) as (select 1 union all select case when n < 1000 then n + 1 else 1000 end from t) select n from t where n <= 70; x int; begin open c; for i in 1..70 loop fetch c into x; end loop; raise notice '%', x; end $$;
reset statement_timeout;
-- immutable functions that read the session's settings or the catalogs all the same
create table cz as select i, timestamptz '2024-03-30 12:30+00' + i * interval '7 hours' d from generate_series(1, 90) i; analyze cz;
do $$ declare c cursor for select i, age(d, timestamptz '2020-02-29 12:00+00') g from cz; x int; g interval; begin open c;
  for i in 1..60 loop fetch c into x, g; if i % 7 = 0 then perform set_config('timezone', (array['Asia/Tokyo', 'America/New_York', 'UTC', 'Europe/Berlin'])[i / 7 % 4 + 1], true); end if; if i % 7 < 3 then raise notice '% %', x, g; end if; end loop; end $$;
create text search configuration ctc (copy = english);
do $$ declare c cursor for select i, to_tsvector('ctc'::regconfig, 'the running dogs ' || i) v, ts_headline('ctc'::regconfig, 'running dogs', plainto_tsquery('ctc'::regconfig, 'dog')) h from cz; r record; begin open c;
  for i in 1..30 loop fetch c into r; if i = 12 then alter text search configuration ctc alter mapping for asciiword with simple; end if; if i in (11, 12, 13, 14, 30) then raise notice '%', r; end if; end loop; end $$;
drop text search configuration ctc; drop table cz;
-- loop targets: a table's rowtype, a composite type, wider and narrower scalars, a domain over a rowtype, system columns
create table cr (id int, v varchar(20), a smallint, n numeric(8, 2), t text); insert into cr select i, 'v' || i, i % 9, i / 4.0, repeat('t', i % 5) from generate_series(1, 400) i;
analyze cr; create type cp as (id int, v varchar(20)); create domain cd as cp check ((value).id is distinct from 333);
create function targets() returns setof text language plpgsql as $$ declare r cr%rowtype; p cp; d cd; b bigint; t text; j int; s varchar(3); z bigint := 0; q record; n numeric; c cursor for select * from cr; w cursor for select id, v, a from cr; begin
  for r in select * from cr loop z := z * 7 % 1000003 + r.id + r.a + length(r.v || r.t); if r.id % 90 = 0 then r.v := 'mine'; r.id := null; end if; end loop; return next format('%s %s', z, r);
  for r in execute 'select * from cr where id < 200' loop z := z * 7 % 1000003 + r.id + r.a + length(r.v || r.t); continue when r.id % 3 = 0; exit when r.id = 170; end loop; return next format('%s %s', z, r);
  for p in select id, v from cr loop z := z * 7 % 1000003 + p.id + length(p.v); end loop; return next format('%s %s', z, p);
  for b, t, j in select id, v, a from cr loop z := z * 7 % 1000003 + b + j + length(t); end loop; return next format('%s %s %s %s', z, b, t, j);
  for n, t in select cr.n * 2, cr.id from cr loop z := z * 7 % 1000003 + n::int + length(t); end loop; return next format('%s %s %s', z, n, t);
  begin for b, s in select id, v from cr loop z := b; end loop; exception when others then return next format('%s %s %s', z, b, sqlerrm); end;
  begin for d in select id, v from cr loop z := d.id; end loop; exception when others then return next format('%s %s %s', z, d, sqlerrm); end;
  for q in select id, v, a from cr loop if q.id % 60 = 0 then q := row(q.id, 'x'); end if; z := z * 7 % 1000003 + length(q::text); end loop; return next format('%s %s', z, q);
  open c; loop fetch c into r; exit when not found; z := z * 7 % 1000003 + r.id + length(r.v); if r.id = 100 then r := null; end if; end loop; return next format('%s %s', z, r); close c;
  open w; loop fetch w into b, t, j; exit when not found; z := z * 7 % 1000003 + b + j + length(t); end loop; return next format('%s %s %s', z, b, t); close w;
end $$;
select * from targets();
create procedure toasted() language plpgsql as $$ declare c cursor for select id, t from ctt; x int; y text; r record; z bigint := 0; begin
  open c; for i in 1..40 loop fetch c into x, y; z := z + length(y); end loop; close c; open c; for i in 1..40 loop fetch c into r; z := z + length(r.t); end loop; raise notice '% %', z, length(r.t);
  for r in select id, t from ctt loop z := z + length(r.t); if r.id % 15 = 0 then commit; end if; end loop; raise notice '%', z; end $$;
create table ctt (id int, t text); alter table ctt alter t set storage external; insert into ctt select i, repeat(chr(65 + i % 26), 5000) from generate_series(1, 60) i; analyze ctt;
call toasted();
drop table cr, ctt cascade; drop domain cd; drop type cp;
-- a trigger that returns a record a cursor's row took from NEW returns that row
create table src as select i id, ('s' || i)::text v from generate_series(1, 30) i; create table dst (id int, v text); analyze src;
create function trf() returns trigger language plpgsql as $$ declare r dst%rowtype; c cursor for select id, v from src; n int := 0; begin
  if new.id = 100 then open c; for i in 1..3 loop fetch c into r; end loop; r := new; fetch c into r; close c; return r; end if;
  if new.id = 101 then for r in select id, v from src loop n := n + 1; exit when n = 14; r := new; end loop; return r; end if;
  if new.id = 102 then for r in c loop n := n + 1; exit when n = 5; r := new; end loop; end if;
  open c; for i in 1..3 loop fetch c into r; end loop; r := new; r.v := r.v || '!'; return r; end $$;
create trigger tr before insert on dst for each row execute function trf(); insert into dst values (100, 'new'), (101, 'new'), (102, 'new'), (103, 'new') returning *;
drop table src, dst; drop function trf;
-- a FETCH that has its row does no work for the next: it takes a part of the time of the one that finds the end
create function lasts(q text, k int) returns text language plpgsql as $$ declare c refcursor; x int; t timestamptz; a interval := '1 day'; b interval := '1 day'; n int; begin
  for i in 1..5 loop open c for execute q; n := 0; for j in 1..k - 1 loop fetch c into x; n := n + 1; end loop; t := clock_timestamp(); fetch c into x; a := least(a, clock_timestamp() - t); n := n + found::int;
    t := clock_timestamp(); fetch c into x; b := least(b, clock_timestamp() - t); close c; end loop; return format('%s rows, at once %s', n, a * 4 < b); end $$;
create table qu (id int, v int) with (autovacuum_enabled = off); insert into qu select i, i from generate_series(1, 300000) i; delete from qu where id > 5; select count(*) from qu;
create table fa as select i id, case when i <= 40 then 1 else 0 end v from generate_series(1, 300000) i; create table hi as select 7 k, i v from generate_series(1, 20000) i; create table ho as select i id, 7 k, case when i <= 3 then 19999 else 20001 end v from generate_series(1, 100) i;
analyze fa; analyze hi; analyze ho;
select lasts('select id from qu', 5), lasts('select id from fa where v = 1', 40);
set enable_mergejoin = off; set enable_nestloop = off; select lasts('select o.id from ho o join hi i on i.k = o.k and i.v > o.v', 3);
set enable_nestloop = on; set enable_hashjoin = off; set enable_material = off; select lasts('select o.id from ho o join hi i on i.k = o.k and i.v > o.v', 3);
reset enable_mergejoin; reset enable_nestloop; reset enable_hashjoin; reset enable_material; drop table qu, fa, hi, ho; drop function lasts;
-- quick expressions
do $$ declare i int := 2147483600; b bigint := 1; f bool; n int; begin
  for k in 1..47 loop i := i + 1; end loop; raise notice '%', i;
  begin i := i + 1; exception when others then raise notice '% %', sqlstate, sqlerrm; end;
  begin i := i / 0; exception when others then raise notice '% %', sqlstate, sqlerrm; end;
  begin i := b * 9000000000; exception when others then raise notice '% %', sqlstate, sqlerrm; end;
  f := n = 1; raise notice '%', f; f := n is null and i > 5; raise notice '%', f; f := n = 1 or i > 5; raise notice '%', f; f := not (n = 1 and i < 5); raise notice '%', f;
  b := i; b := b * 4 - i % 10 + (-i) / 7; raise notice '%', b; n := b; raise exception 'no'; exception when others then raise notice '% %', sqlstate, sqlerrm; end $$;
create function rs(n int) returns int language plpgsql as $$ begin if n <= 0 then return 0; end if; return rs(n - 1) + n; end $$;
select rs(50);
create schema o; create function o.pl(int, int) returns int language sql as 'select $1 operator(pg_catalog.*) 100 operator(pg_catalog.+) $2'; create operator o.+ (leftarg = int, rightarg = int, function = o.pl);
create function pth() returns text language plpgsql as $$ declare i int := 1; s text := ''; begin for k in 1..3 loop i := i + 1; s := s || i || ' '; if k = 1 then perform set_config('search_path', 'o, pg_catalog, public', true); end if; end loop; return s; end $$;
begin; select pth(); rollback; select pth();
drop schema o cascade; drop table ct, log cascade; drop sequence cs; drop domain pos;
