# A column made NOT NULL, or its constraint validated, says nothing of the row versions a snapshot from before the change
# still reads: they may hold a NULL there. Every road to them, and the statement as another session ran it, before the change
# and after, answer as they would without the constraint. What the planner itself decides by the catalog (IS NULL, count(k),
# coalesce) stays the planner's.
setup
{
 CREATE TYPE nn_pair AS (x int, y text);
 CREATE TABLE nn_set (a int, b text, k int, t text, n numeric, u uuid, m nn_pair);
 INSERT INTO nn_set SELECT g, NULL, CASE WHEN g <> 2 THEN g END, CASE WHEN g <> 2 THEN 't' || g END, CASE WHEN g <> 2 THEN g * 1.5 END,
  CASE WHEN g <> 2 THEN md5(g::text)::uuid END, CASE WHEN g <> 2 THEN ROW(g, 'm' || g)::nn_pair END FROM generate_series(1, 1000) g;
 CREATE TABLE nn_val (LIKE nn_set);
 INSERT INTO nn_val SELECT * FROM nn_set;
 ALTER TABLE nn_val ADD CONSTRAINT nn_k NOT NULL k NOT VALID, ADD CONSTRAINT nn_t NOT NULL t NOT VALID, ADD CONSTRAINT nn_n NOT NULL n NOT VALID;
 CREATE INDEX ON nn_set (a); CREATE INDEX ON nn_set (k); CREATE INDEX ON nn_set (t);
 CREATE INDEX ON nn_val (a); CREATE INDEX ON nn_val (k); CREATE INDEX ON nn_val (t);
 CREATE TABLE nn_part (a int, k int) PARTITION BY RANGE (a);
 CREATE TABLE nn_part1 (a int, k int);
 INSERT INTO nn_part1 VALUES (1, 1), (2, NULL), (3, 3);
 ALTER TABLE nn_part1 ADD CONSTRAINT nn_pk NOT NULL k NOT VALID;
 ALTER TABLE nn_part ATTACH PARTITION nn_part1 FOR VALUES FROM (0) TO (10);
 CREATE TABLE nn_x (x int);
 INSERT INTO nn_x VALUES (1), (2), (3), (-20);
 CREATE FUNCTION nn_late() RETURNS text LANGUAGE plpgsql STABLE AS
  $$ BEGIN PERFORM pg_advisory_xact_lock_shared(4711); RETURN (SELECT string_agg(concat(k, '-', t), ',' ORDER BY a) FROM nn_set WHERE a < 4); END $$;
}
setup { VACUUM ANALYZE nn_set; }
setup { VACUUM ANALYZE nn_val; }

teardown
{
 DROP TABLE nn_set, nn_val, nn_part, nn_x;
 DROP FUNCTION nn_late;
 DROP TYPE nn_pair;
}

session s1
setup
{
 SET max_parallel_workers_per_gather = 0;
 PREPARE p_set AS SELECT a, k, t, n FROM nn_set WHERE a < 4 ORDER BY a;
 PREPARE p_val AS SELECT a, k, t, n FROM nn_val WHERE a < 4 ORDER BY a;
}
step s1warm	{ EXECUTE p_set; EXECUTE p_val; SELECT a, k, t, n, u, m FROM nn_set WHERE a BETWEEN 1 AND 3 ORDER BY a; }
step s1b	{ BEGIN ISOLATION LEVEL REPEATABLE READ; SELECT count(*) FROM nn_x; }
step s1ser	{ BEGIN ISOLATION LEVEL SERIALIZABLE; SELECT count(*) FROM nn_x; }
step s1exec	{ EXECUTE p_set; EXECUTE p_val; }
step s1seq	{ SET LOCAL enable_seqscan = on; SET LOCAL enable_indexscan = off; SET LOCAL enable_bitmapscan = off; SET LOCAL enable_indexonlyscan = off; }
step s1idx	{ SET LOCAL enable_seqscan = off; SET LOCAL enable_indexscan = on; SET LOCAL enable_bitmapscan = off; SET LOCAL enable_indexonlyscan = off; }
step s1bmp	{ SET LOCAL enable_seqscan = off; SET LOCAL enable_indexscan = off; SET LOCAL enable_bitmapscan = on; SET LOCAL enable_indexonlyscan = off; }
step s1ios	{ SET LOCAL enable_seqscan = off; SET LOCAL enable_indexscan = on; SET LOCAL enable_bitmapscan = off; SET LOCAL enable_indexonlyscan = on; }
step s1par	{ SET LOCAL enable_seqscan = on; SET LOCAL enable_indexscan = off; SET LOCAL enable_bitmapscan = off; SET LOCAL enable_indexonlyscan = off; SET LOCAL max_parallel_workers_per_gather = 2; SET LOCAL parallel_setup_cost = 0; SET LOCAL parallel_tuple_cost = 0; SET LOCAL min_parallel_table_scan_size = 0; }
step s1cols	{ SELECT a, k, t, n, u, m FROM nn_set WHERE a BETWEEN 1 AND 3 ORDER BY a; SELECT a, k, t, n FROM nn_val WHERE a BETWEEN 1 AND 3 ORDER BY a; SELECT nn_set FROM nn_set WHERE a = 2; }
step s1expr	{ SELECT k + 1, t || 'x', length(t), n * 2, (m).y FROM nn_set WHERE a < 4 ORDER BY a; SELECT a, coalesce(k, -1), CASE WHEN k > 2 THEN 'big' ELSE 'other' END FROM nn_set WHERE a < 4 ORDER BY a; }
step s1agg	{ SELECT k, t, count(*) FROM nn_set WHERE a < 4 GROUP BY k, t ORDER BY k, t; SELECT t, sum(n) FROM nn_set WHERE a < 4 GROUP BY t ORDER BY t; SELECT sum(k), min(k), max(t), avg(n), count(DISTINCT k), count(k) FROM nn_set WHERE a < 4; }
step s1sort	{ SELECT a, k FROM nn_set WHERE a < 4 ORDER BY k DESC NULLS LAST; SELECT a, t FROM nn_set WHERE a < 4 ORDER BY t, a LIMIT 3; SELECT k FROM nn_set ORDER BY k DESC LIMIT 2; SELECT DISTINCT k FROM nn_set WHERE a < 4 ORDER BY k; }
step s1join	{ SET LOCAL enable_mergejoin = off; SET LOCAL enable_nestloop = off; SET LOCAL enable_hashjoin = on; SELECT s.a, x FROM nn_set s JOIN nn_x ON x = s.k WHERE s.a < 4 ORDER BY 1; SELECT x, s.t FROM nn_x LEFT JOIN nn_set s ON x = s.k ORDER BY 1; SET LOCAL enable_mergejoin = on; SET LOCAL enable_hashjoin = off; SELECT s.a, x FROM nn_set s JOIN nn_x ON x = s.k WHERE s.a < 4 ORDER BY 1; }
step s1sub	{ SELECT x FROM nn_x WHERE x NOT IN (SELECT k FROM nn_set WHERE a < 4) ORDER BY 1; SELECT x FROM nn_x WHERE x IN (SELECT k FROM nn_set WHERE a < 4) ORDER BY 1; SELECT x, (SELECT t FROM nn_set s WHERE s.a = x) FROM nn_x ORDER BY 1; SELECT a FROM nn_set WHERE k IS NULL; }
step s1win	{ SELECT a, rank() OVER (ORDER BY k), lag(t) OVER (ORDER BY a) FROM nn_set WHERE a < 4 ORDER BY a; }
step s1fold	{ SELECT a, k IS NULL AS isnull, k IS DISTINCT FROM 3 AS d3, (k > 1) IS TRUE AS big, ROW(k, a) IS NULL AS row, coalesce(NULL, k, a) AS co, greatest(k, 0) IS NULL AS g FROM nn_set WHERE a < 4 ORDER BY a; SELECT count(k), count(coalesce(k, 1)), count(DISTINCT k), count(*) FROM nn_set WHERE a < 4; SELECT a FROM nn_set WHERE coalesce(k, 1) = 1 ORDER BY a; SELECT x, s.k IS NULL AS isnull, coalesce(s.k, 0) AS co FROM nn_x LEFT JOIN nn_set s ON x = s.a ORDER BY 1; }
step s1part	{ SELECT count(k), count(*) FROM nn_part; SELECT a, k IS NULL AS isnull, coalesce(k, 0) AS co FROM nn_part ORDER BY a; SELECT count(k) FROM nn_part1; SELECT a FROM nn_part WHERE k IS NULL; }
step s1pset	{ ALTER TABLE nn_part ALTER k SET NOT NULL; }
step s1cur	{ DECLARE c SCROLL CURSOR FOR SELECT a, k, t FROM nn_val WHERE a < 4 ORDER BY a; FETCH 1 FROM c; DECLARE h CURSOR WITH HOLD FOR SELECT a, k, t FROM nn_val WHERE a < 4 ORDER BY a; }
step s1fetch	{ FETCH ALL FROM c; FETCH BACKWARD ALL FROM c; }
step s1held	{ FETCH ALL FROM h; CLOSE h; }
step s1late	{ SELECT nn_late(); }
step s1own	{ ALTER TABLE nn_set ALTER k SET NOT NULL, ALTER t SET NOT NULL; }
step s1c	{ COMMIT; }
teardown	{ DEALLOCATE ALL; }

session s2
step s2upd	{ UPDATE nn_set SET k = -20, t = 'new', n = 9, u = md5('x')::uuid, m = ROW(1, 'n')::nn_pair WHERE a = 2; UPDATE nn_val SET k = -20, t = 'new', n = 9 WHERE a = 2; }
step s2set	{ ALTER TABLE nn_set ALTER k SET NOT NULL, ALTER t SET NOT NULL, ALTER n SET NOT NULL, ALTER u SET NOT NULL, ALTER m SET NOT NULL; }
step s2val	{ ALTER TABLE nn_val VALIDATE CONSTRAINT nn_k; ALTER TABLE nn_val VALIDATE CONSTRAINT nn_t; ALTER TABLE nn_val VALIDATE CONSTRAINT nn_n; }
step s2lock	{ SELECT pg_advisory_lock(4711); }
step s2unlock	{ SELECT pg_advisory_unlock(4711); }

session s3
setup	{ SET max_parallel_workers_per_gather = 0; PREPARE p_set AS SELECT a, k, t, n FROM nn_set WHERE a < 4 ORDER BY a; }
step s3warm	{ EXECUTE p_set; SELECT a, k, t, n, u, m FROM nn_set WHERE a BETWEEN 1 AND 3 ORDER BY a; SELECT a, k, t, n FROM nn_val WHERE a BETWEEN 1 AND 3 ORDER BY a; SELECT k, t, count(*) FROM nn_set WHERE a < 4 GROUP BY k, t ORDER BY k, t; }
teardown	{ DEALLOCATE ALL; }

# each road under the older snapshot, then the same statements once it is gone
permutation s1b s2upd s2set s2val s1seq s1cols s1expr s1agg s1sort s1join s1sub s1win s1exec s1c s1cols s1exec
permutation s1b s2upd s2set s2val s1idx s1cols s1expr s1agg s1sort s1join s1sub s1win s1c s1cols
permutation s1b s2upd s2set s2val s1bmp s1cols s1expr s1agg s1sort s1join s1sub s1win s1c s1cols
permutation s1b s2upd s2set s2val s1ios s1cols s1expr s1agg s1sort s1join s1sub s1win s1c s1cols
permutation s1b s2upd s2set s2val s1par s1cols s1agg s1join s1c
# programs other statements made, on either side of the change, serve only a snapshot like theirs
permutation s1warm s1warm s3warm s3warm s1ser s2upd s2set s2val s3warm s3warm s1cols s1exec s1agg s1c s1cols s1exec
permutation s1b s2upd s2set s2val s1cols s1agg s1exec s3warm s1cols s1c s3warm
# a cursor opened before, and one that outlives its transaction
permutation s1b s1cur s2upd s2val s1fetch s1c s1held
# a function first reads the table after the change, under its caller's snapshot
permutation s2lock s1late s2upd s2set s2unlock s1late
# the change is the transaction's own
permutation s1b s2upd s1own s1cols s1agg s1sort s1c s1cols
# what the planner folds by the constraint it folds under any snapshot, and over a parent whose partition holds a NULL
permutation s1fold s1b s2upd s2set s1fold s1c s1fold
permutation s1part s1pset s1part
