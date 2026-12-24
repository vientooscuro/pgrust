# What a refused SELECT .. FOR UPDATE is planned again from. Its literals keep
# the reading its message was parsed with; user code its analysis and planning
# run (a domain's CHECK, a folded function) finds a snapshot; and a function
# that closes the cursor being opened does not take it from under its planning.
# The last permutation is a refusal kept: a CTE inside a correlated subquery
# under a LIMIT, whose rows at a recheck PostgreSQL reads from the store filled
# for the row's old version.

setup
{
  CREATE TABLE rps_o (id int PRIMARY KEY, st int);
  CREATE TABLE rps_i (id int PRIMARY KEY, oid int, q int);
  INSERT INTO rps_o SELECT g, g % 2 FROM generate_series(1, 8) g;
  INSERT INTO rps_i SELECT g, 1 + g % 8, g FROM generate_series(1, 40) g;
  CREATE TABLE rps_w (id int PRIMARY KEY, s text);
  INSERT INTO rps_w SELECT g, 'x' FROM generate_series(1, 6) g;
  CREATE TABLE rps_lim (v int);
  INSERT INTO rps_lim VALUES (0);
  CREATE FUNCTION rps_loop(x int) RETURNS bool IMMUTABLE LANGUAGE plpgsql AS $$ DECLARE r record; BEGIN FOR r IN SELECT v FROM rps_lim LOOP IF x <= r.v THEN RETURN false; END IF; END LOOP; RETURN true; END $$;
  CREATE FUNCTION rps_query(x int) RETURNS bool IMMUTABLE LANGUAGE plpgsql AS $$ DECLARE n int; BEGIN SELECT v INTO n FROM rps_lim; RETURN x > n; END $$;
  CREATE FUNCTION rps_sql(x int) RETURNS bool IMMUTABLE LANGUAGE sql AS $$ SELECT x > (SELECT max(v) FROM rps_lim) $$;
  CREATE DOMAIN rps_dloop AS int CHECK (rps_loop(VALUE));
  CREATE DOMAIN rps_dquery AS int CHECK (rps_query(VALUE));
  CREATE DOMAIN rps_dsql AS int CHECK (rps_sql(VALUE));
  CREATE FUNCTION rps_close() RETURNS int IMMUTABLE LANGUAGE plpgsql AS $$ DECLARE c refcursor := 'c'; BEGIN BEGIN CLOSE c; EXCEPTION WHEN OTHERS THEN NULL; END; RETURN 0; END $$;
}
setup { VACUUM ANALYZE rps_o; }
setup { VACUUM ANALYZE rps_i; }
setup { VACUUM ANALYZE rps_w; }

teardown { DROP TABLE rps_o, rps_i, rps_w, rps_lim; DROP DOMAIN rps_dloop, rps_dquery, rps_dsql; DROP FUNCTION rps_loop, rps_query, rps_sql, rps_close; }

session s1
setup       { SET enable_mergejoin = off; SET enable_nestloop = off; }
# plpgsql loaded, and each function compiled
step warm   { SELECT rps_loop(1), rps_query(1), rps_sql(1), rps_close(); }
step loop   { SELECT o.id, i.q, U&'\007B1\007D'::rps_dloop[] AS d FROM rps_o o LEFT JOIN rps_i i ON i.oid = o.id AND i.q > 34 WHERE o.st = 0 ORDER BY o.id FOR UPDATE OF o; }
step query  { SELECT o.id, i.q, U&'\007B1\007D'::rps_dquery[] AS d FROM rps_o o LEFT JOIN rps_i i ON i.oid = o.id AND i.q > 34 WHERE o.st = 0 ORDER BY o.id FOR UPDATE OF o; }
step sql    { SELECT o.id, i.q, U&'\007B1\007D'::rps_dsql[] AS d FROM rps_o o LEFT JOIN rps_i i ON i.oid = o.id AND i.q > 34 WHERE o.st = 0 ORDER BY o.id FOR UPDATE OF o; }
step b      { BEGIN; }
step decl   { DECLARE c CURSOR FOR SELECT o.id, i.q, U&'\007B1\007D'::rps_dloop[] AS d FROM rps_o o LEFT JOIN rps_i i ON i.oid = o.id AND i.q > 34 WHERE o.st = 0 ORDER BY o.id FOR UPDATE OF o; }
step shut   { DECLARE c CURSOR FOR SELECT o.id, i.q FROM rps_o o LEFT JOIN rps_i i ON i.oid = o.id AND i.q > 34 WHERE o.st = rps_close() ORDER BY o.id FOR UPDATE OF o; }
step fall   { FETCH ALL FROM c; }
step c      { COMMIT; }
step off    { SET escape_string_warning = off; SET standard_conforming_strings = off; SELECT 'a\\b' AS s; SELECT o.id, 'a\\b' AS s, i.q FROM rps_o o LEFT JOIN rps_i i ON i.oid = o.id AND i.q > 34 WHERE o.st = 0 ORDER BY o.id FOR UPDATE OF o; }
step on     { SET standard_conforming_strings = on; SELECT 'a\\b' AS s; SELECT o.id, 'a\\b' AS s, i.q FROM rps_o o LEFT JOIN rps_i i ON i.oid = o.id AND i.q > 34 WHERE o.st = 0 ORDER BY o.id FOR UPDATE OF o; }
# writes, and a WITH: its CTE's parse tree is replaced by the first analysis
step woff   { SET escape_string_warning = off; SET enable_hashjoin = off; SET standard_conforming_strings = off; UPDATE rps_w SET s = 'a\\b' WHERE NOT EXISTS (SELECT 1 FROM rps_o o WHERE o.id = rps_w.id AND o.st = 1) RETURNING id, s; }
step wwith  { SET enable_hashjoin = off; WITH c AS (SELECT 1 AS x) UPDATE rps_w SET s = 'y' WHERE NOT EXISTS (SELECT 1 FROM rps_o o WHERE o.id = rps_w.id AND o.st = 1) RETURNING id, s; }
step with   { WITH c AS (SELECT 1 AS x) SELECT o.id, i.q FROM rps_o o LEFT JOIN rps_i i ON i.oid = o.id AND i.q > 34 WHERE o.st = 0 ORDER BY o.id FOR UPDATE OF o; }
step cte    { SELECT o.id, (WITH x AS MATERIALIZED (SELECT i.q FROM rps_i i WHERE i.oid = o.id) SELECT sum(q) FROM x) AS s FROM rps_o o ORDER BY o.id LIMIT 3 FOR UPDATE; }

permutation warm loop loop
permutation warm query query
permutation warm sql sql
permutation warm b decl fall c
permutation warm b shut fall c
permutation off on
permutation woff
permutation wwith
permutation with
permutation cte
