# EvalPlanQual over a correlated subquery that reads a CTE of its own: PostgreSQL's
# recheck reads the rows the CTE stored for the version of the row the statement
# read, not those the newest version's values make. A CTE the planner inlines, one
# the statement had not run yet (late), and one of the write's own lists (RETURNING,
# a MERGE action) are computed from the newest version. So is one the old version's
# evaluation did not read (gated), once for all that then read it (inner2).

setup
{
  CREATE TABLE csp_a (id int PRIMARY KEY, k int, s bigint);
  CREATE TABLE csp_b (k int, v int);
  CREATE TABLE csp_o (id int PRIMARY KEY);
  CREATE TABLE csp_z (id int PRIMARY KEY, k int);
  CREATE TABLE csp_e (g int, k int);
  INSERT INTO csp_a SELECT g, g, 0 FROM generate_series(1, 3) g;
  INSERT INTO csp_b SELECT g, 100 * g + j FROM generate_series(1, 13) g, generate_series(1, 2) j;
  INSERT INTO csp_o SELECT g FROM generate_series(1, 3) g;
  INSERT INTO csp_z VALUES (1, 4);
  INSERT INTO csp_e VALUES (12, 1), (12, 2), (3, 1), (3, 3);
  CREATE FUNCTION csp_f(int) RETURNS bigint LANGUAGE plpgsql AS $$
  DECLARE r bigint;
  BEGIN
    SELECT (WITH c AS MATERIALIZED (SELECT v FROM csp_b b WHERE b.k = z.k) SELECT sum(v) FROM c) INTO r FROM csp_z z WHERE z.id = $1 FOR UPDATE;
    RETURN r;
  END $$;
}

teardown
{
  DROP FUNCTION csp_f(int);
  DROP TABLE csp_a, csp_b, csp_o, csp_z, csp_e;
}

session s1
step b1    { BEGIN; }
step up1   { UPDATE csp_a SET k = k + 10 WHERE id = 1; }
step up2   { UPDATE csp_a SET k = k + 10 WHERE id = 2; }
step up3   { UPDATE csp_a SET k = k + 10 WHERE id = 3; }
step same2 { UPDATE csp_a SET s = 1 WHERE id = 2; }
step gone2 { DELETE FROM csp_a WHERE id = 2; }
step c1    { COMMIT; }

session s2
setup          { SET enable_hashjoin = off; SET enable_mergejoin = off; }
step hash      { SET enable_hashjoin = on; SET enable_nestloop = off; }
step merge     { SET enable_hashjoin = off; SET enable_mergejoin = on; }
step b2        { BEGIN; }
step ser2      { BEGIN ISOLATION LEVEL SERIALIZABLE; }
step sp2       { SAVEPOINT s; }
step back2     { ROLLBACK TO s; }
step inl       { SELECT a.id, a.k, (WITH c AS NOT MATERIALIZED (SELECT v FROM csp_b b WHERE b.k = a.k) SELECT sum(v) FROM c) AS s FROM csp_a a FOR UPDATE; }
step mat       { SELECT a.id, a.k, (WITH c AS MATERIALIZED (SELECT v FROM csp_b b WHERE b.k = a.k) SELECT sum(v) FROM c) AS s FROM csp_a a FOR UPDATE; }
step self      { SELECT a.id, a.k, (WITH c AS MATERIALIZED (SELECT v FROM csp_b b WHERE b.k = a.k) SELECT sum(c.v + d.v) FROM c JOIN c d ON d.v = c.v) AS s FROM csp_a a FOR UPDATE; }
step nest      { SELECT a.id, a.k, (WITH c AS MATERIALIZED (WITH e AS MATERIALIZED (SELECT v FROM csp_b b WHERE b.k = a.k) SELECT v + 1 AS v FROM e) SELECT sum(v) FROM c) AS s FROM csp_a a FOR UPDATE; }
step rec       { SELECT a.id, a.k, (WITH RECURSIVE r(n) AS (SELECT a.k UNION ALL SELECT n + 1 FROM r WHERE n < a.k + 3) SELECT sum(n) FROM r) AS s FROM csp_a a FOR UPDATE; }
step outer     { SELECT a.id, a.k, (WITH c AS MATERIALIZED (SELECT v FROM csp_b b WHERE b.k = a.k) SELECT sum(v + a.k) FROM c WHERE v > a.k) AS s FROM csp_a a FOR UPDATE; }
step lmat      { SELECT a.id, a.k, (WITH c AS MATERIALIZED (SELECT v FROM csp_b b WHERE b.k = a.k) SELECT sum(v) FROM c) AS s FROM csp_a a ORDER BY a.id LIMIT 3 FOR UPDATE; }
step lself     { SELECT a.id, a.k, (WITH c AS MATERIALIZED (SELECT v FROM csp_b b WHERE b.k = a.k) SELECT sum(c.v + d.v) FROM c JOIN c d ON d.v = c.v) AS s FROM csp_a a ORDER BY a.id LIMIT 3 FOR UPDATE; }
step lrec      { SELECT a.id, a.k, (WITH RECURSIVE r(n) AS (SELECT a.k UNION ALL SELECT n + 1 FROM r WHERE n < a.k + 3) SELECT sum(n) FROM r) AS s FROM csp_a a ORDER BY a.id LIMIT 3 FOR UPDATE; }
step fmat      { SELECT a.id, a.k FROM csp_a a WHERE (WITH c AS MATERIALIZED (SELECT v FROM csp_b b WHERE b.k = a.k) SELECT sum(v) FROM c) < 1000 FOR UPDATE; }
step frec      { SELECT a.id, a.k FROM csp_a a WHERE (WITH RECURSIVE r(n) AS (SELECT a.k UNION ALL SELECT n + 1 FROM r WHERE n < a.k + 3) SELECT sum(n) FROM r) < 40 FOR UPDATE; }
step flmat     { SELECT a.id, a.k FROM csp_a a WHERE (WITH c AS MATERIALIZED (SELECT v FROM csp_b b WHERE b.k = a.k) SELECT sum(v) FROM c) < 1000 ORDER BY a.id LIMIT 3 FOR UPDATE; }
step late      { SELECT a.id, a.k, CASE WHEN a.k > 10 THEN (WITH c AS MATERIALIZED (SELECT v FROM csp_b b WHERE b.k = a.k) SELECT sum(v) FROM c) END AS s FROM csp_a a FOR UPDATE; }
step join      { SELECT a.id, o.id, (WITH c AS MATERIALIZED (SELECT v FROM csp_b b WHERE b.k = a.k) SELECT sum(v) FROM c) AS s FROM csp_a a JOIN csp_o o ON o.id = a.id FOR UPDATE OF a; }
step gated     { SELECT a.id, a.k, (WITH c AS MATERIALIZED (SELECT v FROM csp_b b WHERE b.k = a.k) SELECT sum(v) FROM c WHERE a.k > 10) AS s FROM csp_a a FOR UPDATE; }
step ungated   { SELECT a.id, a.k, (WITH c AS MATERIALIZED (SELECT v FROM csp_b b WHERE b.k = a.k) SELECT sum(v) FROM c WHERE a.k < 10) AS s FROM csp_a a FOR UPDATE; }
step inner2    { SELECT a.id, a.k, (SELECT count(*) FROM csp_e e WHERE e.g = a.k AND (WITH c AS MATERIALIZED (SELECT v FROM csp_b b WHERE b.k = e.k) SELECT sum(v) FROM c) = 203) AS n FROM csp_a a FOR UPDATE; }
step ugated    { UPDATE csp_a a SET s = (WITH c AS MATERIALIZED (SELECT v FROM csp_b b WHERE b.k = a.k) SELECT sum(v) FROM c WHERE a.k > 10) RETURNING id, k, s; }
step umat      { UPDATE csp_a a SET s = (WITH c AS MATERIALIZED (SELECT v FROM csp_b b WHERE b.k = a.k) SELECT sum(v) FROM c) RETURNING id, k, s; }
step urec      { UPDATE csp_a a SET s = (WITH RECURSIVE r(n) AS (SELECT a.k UNION ALL SELECT n + 1 FROM r WHERE n < a.k + 3) SELECT sum(n) FROM r) RETURNING id, k, s; }
step uret      { UPDATE csp_a a SET s = 5 RETURNING id, k, (WITH c AS MATERIALIZED (SELECT v FROM csp_b b WHERE b.k = a.k) SELECT sum(v) FROM c) AS r; }
step uboth     { UPDATE csp_a a SET s = (WITH c AS MATERIALIZED (SELECT v FROM csp_b b WHERE b.k = a.k) SELECT sum(v) FROM c) RETURNING id, k, s, (WITH c AS MATERIALIZED (SELECT v FROM csp_b b WHERE b.k = a.k) SELECT sum(v) FROM c) AS r; }
step mset      { MERGE INTO csp_a a USING csp_o o ON o.id = a.id WHEN MATCHED AND (WITH c AS MATERIALIZED (SELECT v FROM csp_b b WHERE b.k = a.k) SELECT sum(v) FROM c) > 1000 THEN UPDATE SET s = -(WITH c AS MATERIALIZED (SELECT v FROM csp_b b WHERE b.k = a.k) SELECT sum(v) FROM c) WHEN MATCHED THEN UPDATE SET s = (WITH c AS MATERIALIZED (SELECT v FROM csp_b b WHERE b.k = a.k) SELECT sum(v) FROM c) RETURNING a.id, a.k, a.s; }
step dmat      { DELETE FROM csp_a a WHERE (WITH c AS MATERIALIZED (SELECT v FROM csp_b b WHERE b.k = a.k) SELECT sum(v) FROM c) < 1000 RETURNING id, k; }
step dlist     { DELETE FROM csp_a a RETURNING id, k, (WITH c AS MATERIALIZED (SELECT v FROM csp_b b WHERE b.k = a.k) SELECT sum(v) FROM c) AS s; }
step cur       { DECLARE cu CURSOR FOR SELECT a.id, a.k, (WITH c AS MATERIALIZED (SELECT v FROM csp_b b WHERE b.k = a.k) SELECT sum(v) FROM c) AS s FROM csp_a a FOR UPDATE; FETCH 2 FROM cu; FETCH ALL FROM cu; }
step div       { SELECT a.id, a.k, (WITH c AS MATERIALIZED (SELECT v FROM csp_b b WHERE b.k = a.k) SELECT sum(v) FROM c) AS s, 100 / (a.k - 12) AS d FROM csp_a a FOR UPDATE; }
step fn        { SELECT a.id, a.k, CASE WHEN a.k > 10 THEN csp_f(1) END AS f, (WITH c AS MATERIALIZED (SELECT v FROM csp_b b WHERE b.k = a.k) SELECT sum(v) FROM c) AS s FROM csp_a a FOR UPDATE; }
step look2     { SELECT * FROM csp_a ORDER BY id; }
step c2        { COMMIT; }

session s3
step b3    { BEGIN; }
step upz   { UPDATE csp_z SET k = 5 WHERE id = 1; }
step c3    { COMMIT; }

permutation b1 up2 b2 inl c1 look2 c2
permutation b1 up2 b2 mat c1 look2 c2
permutation b1 up2 b2 self c1 look2 c2
permutation b1 up2 b2 nest c1 look2 c2
permutation b1 up2 b2 rec c1 look2 c2
permutation b1 up2 b2 outer c1 look2 c2
permutation b1 up2 b2 lmat c1 look2 c2
permutation b1 up2 b2 lself c1 look2 c2
permutation b1 up2 b2 lrec c1 look2 c2
permutation b1 up2 b2 fmat c1 look2 c2
permutation b1 up2 b2 frec c1 look2 c2
permutation b1 up2 b2 flmat c1 look2 c2
permutation b1 up2 b2 join c1 look2 c2
permutation b1 up2 b2 umat c1 look2 c2
permutation b1 up2 b2 urec c1 look2 c2
permutation b1 up2 b2 uret c1 look2 c2
permutation b1 up2 b2 uboth c1 look2 c2
permutation b1 up2 b2 mset c1 look2 c2
permutation b1 up2 b2 dmat c1 look2 c2
permutation b1 up2 b2 dlist c1 look2 c2
permutation b1 up2 b2 cur c1 look2 c2
permutation b1 up1 up3 b2 mat c1 c2
permutation b1 up1 up3 b2 lmat c1 c2
permutation b1 up1 up3 b2 umat c1 look2 c2
permutation b1 same2 b2 mat c1 c2
permutation b1 up1 up3 b2 late c1 c2
permutation b1 gone2 b2 mat c1 c2
permutation b1 up2 b2 sp2 div c1 back2 mat c2
permutation b1 up2 b3 upz b2 fn c1 c3 c2
permutation b1 up2 ser2 mat c1 c2
permutation b1 up2 b2 gated c1 look2 c2
permutation b1 up2 b2 ungated c1 look2 c2
permutation b1 up2 b2 inner2 c1 look2 c2
permutation b1 up2 b2 ugated c1 look2 c2
permutation b1 up1 up3 b2 gated c1 c2
permutation hash b1 up2 b2 mat c1 c2
permutation b1 up2 b2 self c1 c2
permutation b1 up2 b2 lself c1 c2
permutation b1 up2 b2 inner2 c1 c2
permutation merge b1 up2 b2 mat c1 c2
permutation b1 up2 b2 gated c1 c2
