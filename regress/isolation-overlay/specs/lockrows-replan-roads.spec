# A row-locking SELECT whose first plan Gravity refuses (a hash join
# over one that drains its build side) runs under another plan on every road
# that opens a portal: the statement itself, not another one of its message,
# with its rows locked. EXPLAIN shows the plan it runs under.

setup
{
  CREATE TABLE rpl_o (id int PRIMARY KEY, st int);
  CREATE TABLE rpl_i (id int PRIMARY KEY, oid int, q int);
  INSERT INTO rpl_o SELECT g, g % 2 FROM generate_series(1, 8) g;
  INSERT INTO rpl_i SELECT g, 1 + g % 8, g FROM generate_series(1, 40) g;
  CREATE FUNCTION rpl_any(x int, OUT loops int, OUT fetches int, OUT ids int) LANGUAGE plpgsql AS $$ DECLARE c refcursor; r record; BEGIN loops := 0; fetches := 0; ids := 0; FOR r IN SELECT o.id, i.q FROM rpl_o o LEFT JOIN rpl_i i ON i.oid = o.id AND i.q > 34 LEFT JOIN rpl_i j ON j.oid = o.id AND j.q < 4 WHERE o.st = x FOR UPDATE OF o LOOP loops := loops + 1; ids := ids + r.id; END LOOP; OPEN c FOR SELECT o.id, i.q FROM rpl_o o LEFT JOIN rpl_i i ON i.oid = o.id AND i.q > 34 LEFT JOIN rpl_i j ON j.oid = o.id AND j.q < 4 WHERE o.st = x FOR UPDATE OF o; LOOP FETCH c INTO r; EXIT WHEN NOT FOUND; fetches := fetches + 1; ids := ids + r.id; END LOOP; CLOSE c; END $$;
  CREATE FUNCTION rpl_loop() RETURNS text LANGUAGE plpgsql AS $$ DECLARE r record; a text := ''; BEGIN FOR r IN SELECT o.id, i.q FROM rpl_o o LEFT JOIN rpl_i i ON i.oid = o.id AND i.q > 34 LEFT JOIN rpl_i j ON j.oid = o.id AND j.q < 4 WHERE o.st = 0 ORDER BY o.id FOR UPDATE OF o LOOP a := a || ' ' || r.id || ':' || coalesce(r.q, 0); END LOOP; RETURN a; END $$;
  CREATE FUNCTION rpl_dyn(x int) RETURNS text LANGUAGE plpgsql AS $$ DECLARE r record; a text := ''; BEGIN FOR r IN EXECUTE 'SELECT o.id, i.q FROM rpl_o o LEFT JOIN rpl_i i ON i.oid = o.id AND i.q > 34 LEFT JOIN rpl_i j ON j.oid = o.id AND j.q < 4 WHERE o.st = ' || x || ' ORDER BY o.id FOR UPDATE OF o' LOOP a := a || ' ' || r.id || ':' || coalesce(r.q, 0); END LOOP; RETURN a; END $$;
  CREATE FUNCTION rpl_using(x int) RETURNS text LANGUAGE plpgsql AS $$ DECLARE r record; a text := ''; BEGIN FOR r IN EXECUTE 'SELECT o.id, i.q FROM rpl_o o LEFT JOIN rpl_i i ON i.oid = o.id AND i.q > 34 LEFT JOIN rpl_i j ON j.oid = o.id AND j.q < 4 WHERE o.st = $1 ORDER BY o.id FOR UPDATE OF o' USING x LOOP a := a || ' ' || r.id || ':' || coalesce(r.q, 0); END LOOP; RETURN a; END $$;
  CREATE FUNCTION rpl_cur(x int) RETURNS text LANGUAGE plpgsql AS $$ DECLARE c refcursor; r record; a text := ''; BEGIN OPEN c FOR SELECT o.id, i.q FROM rpl_o o LEFT JOIN rpl_i i ON i.oid = o.id AND i.q > 34 LEFT JOIN rpl_i j ON j.oid = o.id AND j.q < 4 WHERE o.st = x ORDER BY o.id FOR UPDATE OF o; LOOP FETCH c INTO r; EXIT WHEN NOT FOUND; a := a || ' ' || r.id || ':' || coalesce(r.q, 0); END LOOP; CLOSE c; RETURN a; END $$;
  CREATE FUNCTION rpl_sql(x int) RETURNS TABLE (id int, q int) LANGUAGE sql AS $$ SELECT o.id, i.q FROM rpl_o o LEFT JOIN rpl_i i ON i.oid = o.id AND i.q > 34 LEFT JOIN rpl_i j ON j.oid = o.id AND j.q < 4 WHERE o.st = x ORDER BY o.id FOR UPDATE OF o $$;
}
setup { VACUUM ANALYZE rpl_o; }
setup { VACUUM ANALYZE rpl_i; }

teardown { DROP TABLE rpl_o, rpl_i; DROP FUNCTION rpl_loop, rpl_dyn, rpl_using, rpl_cur, rpl_any, rpl_sql; }

session s1
step b1     { BEGIN; }
step touch2 { UPDATE rpl_o SET st = st WHERE id = 2; }
step odd2   { UPDATE rpl_o SET st = 1 WHERE id = 2; }
step c1     { COMMIT; }

session s2
setup       { SET enable_mergejoin = off; SET enable_nestloop = off; }
step b2     { BEGIN; }
step ser2   { BEGIN ISOLATION LEVEL SERIALIZABLE; }
step x      { EXPLAIN (COSTS OFF) SELECT o.id, i.q FROM rpl_o o LEFT JOIN rpl_i i ON i.oid = o.id AND i.q > 34 LEFT JOIN rpl_i j ON j.oid = o.id AND j.q < 4 WHERE o.st = 0 ORDER BY o.id FOR UPDATE OF o; }
step one    { SELECT o.id, i.q FROM rpl_o o LEFT JOIN rpl_i i ON i.oid = o.id AND i.q > 34 LEFT JOIN rpl_i j ON j.oid = o.id AND j.q < 4 WHERE o.st = 0 ORDER BY o.id FOR UPDATE OF o; }
step many   { SELECT 1 AS one; SELECT o.id, i.q FROM rpl_o o LEFT JOIN rpl_i i ON i.oid = o.id AND i.q > 34 LEFT JOIN rpl_i j ON j.oid = o.id AND j.q < 4 WHERE o.st = 0 ORDER BY o.id FOR UPDATE OF o; SELECT 3 AS three; }
step prep   { PREPARE p (int) AS SELECT o.id, i.q FROM rpl_o o LEFT JOIN rpl_i i ON i.oid = o.id AND i.q > 34 LEFT JOIN rpl_i j ON j.oid = o.id AND j.q < 4 WHERE o.st = $1 ORDER BY o.id FOR UPDATE OF o; }
step exec   { EXECUTE p (0); }
step dealloc { DEALLOCATE p; }
step decl   { DECLARE c CURSOR FOR SELECT o.id, i.q FROM rpl_o o LEFT JOIN rpl_i i ON i.oid = o.id AND i.q > 34 LEFT JOIN rpl_i j ON j.oid = o.id AND j.q < 4 WHERE o.st = 0 ORDER BY o.id FOR UPDATE OF o; }
step declin { SELECT 1 AS one; DECLARE c CURSOR FOR SELECT o.id, i.q FROM rpl_o o LEFT JOIN rpl_i i ON i.oid = o.id AND i.q > 34 LEFT JOIN rpl_i j ON j.oid = o.id AND j.q < 4 WHERE o.st = 0 ORDER BY o.id FOR UPDATE OF o; }
step decllock { SELECT id FROM rpl_o WHERE id = 7 FOR UPDATE; DECLARE c CURSOR FOR SELECT o.id, i.q FROM rpl_o o LEFT JOIN rpl_i i ON i.oid = o.id AND i.q > 34 LEFT JOIN rpl_i j ON j.oid = o.id AND j.q < 4 WHERE o.st = 0 ORDER BY o.id FOR UPDATE OF o; }
step f1     { FETCH 1 FROM c; }
step fall   { FETCH ALL FROM c; }
step whole  { DECLARE c CURSOR FOR SELECT o.id, i.q FROM rpl_o o LEFT JOIN rpl_i i ON i.oid = o.id AND i.q > 34 LEFT JOIN rpl_i j ON j.oid = o.id AND j.q < 4 WHERE o.st = 0 ORDER BY o.id FOR UPDATE OF o; FETCH ALL FROM c; }
step curof  { UPDATE rpl_o SET st = 5 WHERE CURRENT OF c; }
step loop   { SELECT rpl_loop(); }
step dyn    { SELECT rpl_dyn(0); }
step using  { SELECT rpl_using(0); }
step cur    { SELECT rpl_cur(0); }
# no Sort above the join: refused for a reader that may stop before the join's end alone
step any    { SELECT * FROM rpl_any(0); }
step sql    { SELECT * FROM rpl_sql(0); }
step c2     { COMMIT; }

session s3
step free   { SELECT id FROM rpl_o ORDER BY id FOR UPDATE SKIP LOCKED; }

permutation x b2 one free c2
permutation b1 odd2 b2 one c1 free c2
permutation b2 many free c2
permutation prep b2 exec free c2 b1 touch2 b2 exec c1 free c2 dealloc
permutation b2 decl f1 free fall free c2
permutation b2 declin f1 free fall free c2
permutation b2 decllock fall free c2
permutation b2 whole free c2
permutation b2 decl f1 curof fall free c2
permutation b1 odd2 b2 decl fall c1 free c2
permutation b2 loop free c2
permutation b1 odd2 b2 loop c1 free c2
permutation b2 dyn free c2
permutation b2 using free c2
permutation b2 cur free c2
permutation b1 odd2 b2 cur c1 free c2
permutation b2 any free c2
permutation b1 odd2 b2 any c1 free c2
permutation b2 sql free c2
permutation b1 touch2 ser2 decl fall c1 c2
