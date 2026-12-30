# A CTE read under SERIALIZABLE only as far as its reader asks: PostgreSQL locks each row an index scan reads, so rows read
# ahead would turn a writer of a later row into a conflict. A reader that stops (EXISTS, LIMIT, a scalar subquery) or raises
# leaves a writer of row 1500 alone; one that reads the whole CTE, or a writer of row 2, does not. Each pair of transactions
# writes what the other reads, so the second to commit fails where both reads were tracked. The expected output is what
# PostgreSQL 19 printed.
# A plain CTE under a reader that raises, or over a bitmap scan, is not here with that writer: docs/conformance/serializable-locks.md.

setup
{
  CREATE TABLE ccs_ch(id int PRIMARY KEY, parent int, v int) WITH (fillfactor = 10, autovacuum_enabled = off);
  INSERT INTO ccs_ch SELECT i, CASE WHEN i < 2000 THEN i + 1 END, 0 FROM generate_series(1, 2000) i;
  CREATE TABLE ccs_a(id int PRIMARY KEY, v int); INSERT INTO ccs_a VALUES (1, 0);
  ANALYZE ccs_ch; ANALYZE ccs_a;
}

teardown
{
  DROP TABLE ccs_ch, ccs_a;
}

session s1
setup		{ SET enable_seqscan = off; SET enable_bitmapscan = off; SET enable_hashjoin = off; SET enable_mergejoin = off; BEGIN ISOLATION LEVEL SERIALIZABLE; }
step save	{ SAVEPOINT a; }
step back	{ ROLLBACK TO a; }
step rec_exists	{ WITH RECURSIVE c(id, parent) AS (SELECT id, parent FROM ccs_ch WHERE id = 1 UNION ALL SELECT x.id, x.parent FROM c JOIN ccs_ch x ON x.id = c.parent) SELECT EXISTS (SELECT 1 FROM c WHERE id = 3); }
step rec_limit	{ WITH RECURSIVE c(id, parent) AS (SELECT id, parent FROM ccs_ch WHERE id = 1 UNION ALL SELECT x.id, x.parent FROM c JOIN ccs_ch x ON x.id = c.parent) SELECT id FROM c LIMIT 3; }
step rec_filtered	{ WITH RECURSIVE c(id, parent) AS (SELECT id, parent FROM ccs_ch WHERE id = 1 UNION ALL SELECT x.id, x.parent FROM c JOIN ccs_ch x ON x.id = c.parent) SELECT id FROM c WHERE id > 1 LIMIT 2; }
step rec_scalar	{ WITH RECURSIVE c(id, parent) AS (SELECT id, parent FROM ccs_ch WHERE id = 1 UNION ALL SELECT x.id, x.parent FROM c JOIN ccs_ch x ON x.id = c.parent) SELECT (SELECT id FROM c WHERE id = 2 LIMIT 1), (SELECT id FROM c LIMIT 1); }
step rec_sum	{ WITH RECURSIVE c(id, parent) AS (SELECT id, parent FROM ccs_ch WHERE id = 1 UNION ALL SELECT x.id, x.parent FROM c JOIN ccs_ch x ON x.id = c.parent) SELECT sum(1 / (4 - id)) FROM c; }
step rec_whole	{ WITH RECURSIVE c(id, parent) AS (SELECT id, parent FROM ccs_ch WHERE id = 1 UNION ALL SELECT x.id, x.parent FROM c JOIN ccs_ch x ON x.id = c.parent) SELECT count(*) FROM c; }
step cte_exists	{ WITH c AS MATERIALIZED (SELECT * FROM ccs_ch WHERE id > 0) SELECT EXISTS (SELECT 1 FROM c WHERE id = 3); }
step cte_limit	{ WITH c AS MATERIALIZED (SELECT * FROM ccs_ch WHERE id > 0) SELECT id FROM c LIMIT 3; }
step cte_filtered	{ WITH c AS MATERIALIZED (SELECT * FROM ccs_ch WHERE id > 0) SELECT id FROM c WHERE id > 1 LIMIT 2; }
step cte_scalar	{ WITH c AS MATERIALIZED (SELECT * FROM ccs_ch WHERE id > 0) SELECT (SELECT id FROM c WHERE id = 2 LIMIT 1), (SELECT id FROM c LIMIT 1); }
step cte_sum	{ WITH c AS MATERIALIZED (SELECT * FROM ccs_ch WHERE id > 0) SELECT sum(1 / (4 - id)) FROM c; }
step cte_whole	{ WITH c AS MATERIALIZED (SELECT * FROM ccs_ch WHERE id > 0) SELECT count(*) FROM c; }
step nl_exists	{ WITH c AS MATERIALIZED (SELECT a.id, b.id bid FROM ccs_ch a JOIN ccs_ch b ON b.id = a.parent WHERE a.id > 0) SELECT EXISTS (SELECT 1 FROM c WHERE id = 3); }
step nl_sum	{ WITH c AS MATERIALIZED (SELECT a.id, b.id bid FROM ccs_ch a JOIN ccs_ch b ON b.id = a.parent WHERE a.id > 0) SELECT sum(1 / (4 - id)) FROM c; }
step nl_whole	{ WITH c AS MATERIALIZED (SELECT a.id, b.id bid FROM ccs_ch a JOIN ccs_ch b ON b.id = a.parent WHERE a.id > 0) SELECT count(*) FROM c; }
step over_exists	{ WITH c AS MATERIALIZED (SELECT * FROM ccs_ch WHERE id > 0), d AS MATERIALIZED (SELECT id, v + 1 w FROM c) SELECT EXISTS (SELECT 1 FROM d WHERE id = 3); }
step over_whole	{ WITH c AS MATERIALIZED (SELECT * FROM ccs_ch WHERE id > 0), d AS MATERIALIZED (SELECT id, v + 1 w FROM c) SELECT count(*) FROM d; }
step lim_exists	{ WITH c AS MATERIALIZED (SELECT * FROM ccs_ch WHERE id > 0) SELECT EXISTS (SELECT 1 FROM (SELECT id FROM c LIMIT 1800) l WHERE l.id = 3); }
step lim_sum	{ WITH c AS MATERIALIZED (SELECT * FROM ccs_ch WHERE id > 0) SELECT sum(1 / (4 - l.id)) FROM (SELECT id FROM c LIMIT 1800) l; }
step lim_raise	{ WITH c AS MATERIALIZED (SELECT * FROM ccs_ch WHERE id > 0) SELECT 1 / (4 - id) FROM c LIMIT 1800; }
step lim_fetch	{ DECLARE cur CURSOR FOR WITH c AS MATERIALIZED (SELECT * FROM ccs_ch WHERE id > 0) SELECT id FROM c LIMIT 1800; FETCH 3 FROM cur; }
step lim_whole	{ SELECT count(*) FROM (WITH c AS MATERIALIZED (SELECT * FROM ccs_ch WHERE id > 0) SELECT id FROM c LIMIT 1800) l; }
step prep	{ DEALLOCATE ALL; PREPARE p AS WITH c AS MATERIALIZED (SELECT * FROM ccs_ch WHERE id > 0) SELECT EXISTS (SELECT 1 FROM c WHERE id = 3); COMMIT; BEGIN ISOLATION LEVEL READ COMMITTED; EXECUTE p; EXECUTE p; COMMIT; BEGIN ISOLATION LEVEL SERIALIZABLE; }
step p_exists	{ EXECUTE p; }
step bitmap	{ SET LOCAL enable_indexscan = off; SET LOCAL enable_indexonlyscan = off; SET LOCAL enable_bitmapscan = on; }
step bm_exists	{ WITH c AS MATERIALIZED (SELECT * FROM ccs_ch WHERE id BETWEEN 1 AND 1700) SELECT EXISTS (SELECT 1 FROM c WHERE id = 3); }
step w1		{ UPDATE ccs_a SET v = v + 1; }
step c1		{ COMMIT; }

session s2
setup		{ SET enable_seqscan = off; SET enable_bitmapscan = off; BEGIN ISOLATION LEVEL SERIALIZABLE; }
step r2		{ SELECT v FROM ccs_a WHERE id = 1; }
step far	{ UPDATE ccs_ch SET v = 1 WHERE id = 1500; }
step near	{ UPDATE ccs_ch SET v = 1 WHERE id = 2; }
step c2		{ COMMIT; }

permutation rec_exists r2 far w1 c2 c1
permutation rec_exists r2 near w1 c2 c1
permutation rec_limit r2 far w1 c2 c1
permutation rec_filtered r2 far w1 c2 c1
permutation rec_scalar r2 far w1 c2 c1
permutation save rec_sum back r2 far w1 c2 c1
permutation save rec_sum back r2 near w1 c2 c1
permutation rec_whole r2 far w1 c2 c1
permutation cte_exists r2 far w1 c2 c1
permutation cte_exists r2 near w1 c2 c1
permutation cte_limit r2 far w1 c2 c1
permutation cte_filtered r2 far w1 c2 c1
permutation cte_scalar r2 far w1 c2 c1
permutation save cte_sum back r2 near w1 c2 c1
permutation cte_whole r2 far w1 c2 c1
permutation nl_exists r2 far w1 c2 c1
permutation nl_exists r2 near w1 c2 c1
permutation save nl_sum back r2 near w1 c2 c1
permutation nl_whole r2 far w1 c2 c1

permutation over_exists r2 far w1 c2 c1
permutation over_exists r2 near w1 c2 c1
permutation lim_exists r2 far w1 c2 c1
permutation lim_exists r2 near w1 c2 c1
permutation save lim_sum back r2 far w1 c2 c1
permutation save lim_sum back r2 near w1 c2 c1
permutation save lim_raise back r2 far w1 c2 c1
permutation save lim_raise back r2 near w1 c2 c1
permutation lim_fetch r2 far w1 c2 c1
permutation lim_fetch r2 near w1 c2 c1
permutation prep p_exists r2 far w1 c2 c1
permutation prep p_exists r2 near w1 c2 c1
permutation bitmap bm_exists r2 near w1 c2 c1
permutation over_whole r2 far w1 c2 c1
permutation lim_whole r2 far w1 c2 c1
