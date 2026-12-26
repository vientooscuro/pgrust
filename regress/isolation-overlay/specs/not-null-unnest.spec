# A correlated aggregate planned as a join answers for an outer row whose column is NULL as the subselect itself does: under a
# snapshot older than the column's NOT NULL, and over a parent whose constraint its children do not have. A clause that a
# NULL can satisfy, and an expression the outer level would fold by the constraint, are the ones to tell apart.
setup
{
 CREATE TABLE nu_o (a int, k int, g int);
 INSERT INTO nu_o SELECT n, CASE WHEN n <> 6 THEN n % 40 END, n % 20 FROM generate_series(1, 2000) n;
 CREATE TABLE nu_p (a int, k int CONSTRAINT nu_nk NOT NULL NO INHERIT, g int);
 CREATE TABLE nu_c () INHERITS (nu_p);
 INSERT INTO nu_p SELECT n, n % 40, n % 20 FROM generate_series(1, 1000) n;
 INSERT INTO nu_c SELECT n, CASE WHEN n <> 1006 THEN n % 40 END, n % 20 FROM generate_series(1001, 2000) n;
 CREATE TABLE nu_i (a int, b int, v int);
 INSERT INTO nu_i SELECT nullif(n % 50, 0), n % 60, n FROM generate_series(1, 3000) n;
 CREATE TABLE nu_j (a int, b int);
 INSERT INTO nu_j SELECT n % 30, nullif(n % 45, 0) FROM generate_series(1, 400) n;
 CREATE TABLE nu_x (x int);
 CREATE FUNCTION nu_rows(t text) RETURNS TABLE (clause text, a int, k int, answer bigint) LANGUAGE plpgsql AS $$
 DECLARE w text;
 BEGIN
  FOREACH w IN ARRAY ARRAY['i.a IS NOT DISTINCT FROM o.k', 'i.a = o.k OR o.k IS NULL', 'i.a = coalesce(o.k, 7)',
   'i.a = CASE WHEN o.k IS NULL THEN 3 ELSE o.k END', '(i.a < o.k) IS NOT TRUE', 'i.a IN (o.k, 5)', 'i.a < o.k OR i.b < 40',
   'i.a IN (SELECT j.a FROM nu_j j WHERE j.b IS NOT DISTINCT FROM o.k)',
   'i.a IN (SELECT j.a FROM nu_j j WHERE j.b < o.k UNION ALL SELECT j.a FROM nu_j j WHERE j.b < 9)',
   'i.a = o.k', 'i.a < o.k', '(i.a < o.k) IS TRUE', 'NOT (i.a <> o.k)', 'i.a < o.k OR i.b < o.k', 'i.a = o.g AND i.b < o.k',
   'i.a IN (SELECT j.a FROM nu_j j WHERE j.b < o.k)']
  LOOP
   clause := w;
   -- each aggregate in a statement of its own over the whole table: what makes the join the cheaper plan
   FOR a, k, answer IN EXECUTE format('SELECT o.a, o.k, (SELECT sum(i.v) FROM nu_i i WHERE %s) FROM %I o ORDER BY o.a', w, t) LOOP
    IF a IN (6, 7, 1006) THEN RETURN NEXT; END IF;
   END LOOP;
   k := NULL;
   FOR a, answer IN EXECUTE format('SELECT o.a, (SELECT count(*) FROM nu_i i WHERE %s) FROM %I o ORDER BY o.a', w, t) LOOP
    IF a = 6 THEN clause := 'count'; RETURN NEXT; END IF;
   END LOOP;
  END LOOP;
 END $$;
}
setup { VACUUM ANALYZE nu_o; }
setup { VACUUM ANALYZE nu_p; }
setup { VACUUM ANALYZE nu_c; }
setup { VACUUM ANALYZE nu_i; }
setup { VACUUM ANALYZE nu_j; }

teardown
{
 DROP TABLE nu_o, nu_p, nu_c, nu_i, nu_j, nu_x;
 DROP FUNCTION nu_rows;
}

session s1
step s1b	{ BEGIN ISOLATION LEVEL REPEATABLE READ; SELECT count(*) FROM nu_x; }
step s1rows	{ SELECT * FROM nu_rows('nu_o'); }
step s1one	{ SELECT o.a FROM nu_o o WHERE (SELECT count(*) FROM nu_i i WHERE i.a IS NOT DISTINCT FROM o.k) = 0 ORDER BY o.a; SELECT o.a FROM nu_o o WHERE (SELECT count(*) FROM nu_i i WHERE i.a = coalesce(o.k, 7)) = 0 ORDER BY o.a; }
step s1parent	{ SELECT * FROM nu_rows('nu_p'); }
step s1c	{ COMMIT; }

session s2
step s2upd	{ UPDATE nu_o SET k = 6 WHERE k IS NULL; }
step s2set	{ ALTER TABLE nu_o ALTER k SET NOT NULL; }
step s2rows	{ SELECT * FROM nu_rows('nu_o'); }
step s2one	{ SELECT o.a FROM nu_o o WHERE (SELECT count(*) FROM nu_i i WHERE i.a IS NOT DISTINCT FROM o.k) = 0 ORDER BY o.a; SELECT o.a FROM nu_o o WHERE (SELECT count(*) FROM nu_i i WHERE i.a = coalesce(o.k, 7)) = 0 ORDER BY o.a; }

permutation s1b s2upd s2set s1rows s1one s1c s1rows s1one
# plans another session made after the change are not for the older snapshot
permutation s1b s2upd s2set s2rows s2one s2one s1one s1rows s1c
permutation s1parent
