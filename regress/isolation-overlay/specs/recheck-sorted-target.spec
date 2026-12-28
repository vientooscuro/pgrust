# A row that waited for another session's change is rechecked over a merge join whose other side is a subquery's stored row
# and whose target is sorted only once that row asks for it (its filter's SubPlan may raise, so the sort waits). The recheck
# stopped for the sort goes on with the stored row: the rows that waited are written, deleted, merged and locked too. And an
# UPDATE or DELETE whose SubPlan holds an aggregate of its own runs it again over the row's newest version. A recursion without an end is read no further than its
# readers ask, a recheck or not.
setup
{
  CREATE TABLE rst_t (k int PRIMARY KEY, g int, v int);
  CREATE TABLE rst_s (k int, w int);
  CREATE TABLE rst_u (g int, n int);
  INSERT INTO rst_t SELECT i, i % 4, i * 10 FROM generate_series(1, 8) i;
  INSERT INTO rst_s SELECT i, i * 11 FROM generate_series(1, 11) i WHERE i <> 5;
  INSERT INTO rst_u SELECT i, i * 3 FROM generate_series(0, 9) i;
  ANALYZE rst_t; ANALYZE rst_s; ANALYZE rst_u;
}
teardown { DROP TABLE rst_t, rst_s, rst_u; }

session s1
step b1 { BEGIN; }
step v1 { UPDATE rst_t SET v = v + 100 WHERE k <= 4; }
step g1 { UPDATE rst_t SET g = g + 1 WHERE k <= 4; }
step k1 { UPDATE rst_t SET k = k + 20 WHERE k = 2; }
step d1 { DELETE FROM rst_t WHERE k = 2; }
step c1 { COMMIT; }

session s2
setup { SET enable_hashjoin = off; SET enable_nestloop = off; SET enable_indexscan = off; SET enable_indexonlyscan = off; SET enable_bitmapscan = off; SET max_parallel_workers_per_gather = 0; }
step upd { UPDATE rst_t t SET v = t.v + x.w FROM (SELECT k, max(w) w FROM rst_s GROUP BY k) x WHERE t.k = x.k AND (SELECT n FROM rst_u u WHERE u.g = t.g LIMIT 1) > 1 RETURNING t.k, t.g, t.v; }
step del { DELETE FROM rst_t t USING (SELECT k, max(w) w FROM rst_s GROUP BY k) x WHERE t.k = x.k AND (SELECT t.g + 100) > 1 RETURNING t.k, t.v, x.w; }
step mrg { MERGE INTO rst_t t USING (SELECT k, max(w) w FROM rst_s GROUP BY k) x ON t.k = x.k AND (SELECT n FROM rst_u u WHERE u.g = t.g LIMIT 1) > 1 WHEN MATCHED THEN UPDATE SET v = x.w RETURNING t.k, t.v; }
step lck { SELECT t.k, t.g, t.v, x.w FROM rst_t t JOIN (SELECT k, max(w) w FROM rst_s GROUP BY k) x ON t.k = x.k WHERE (SELECT n FROM rst_u u WHERE u.g = t.g LIMIT 1) > 1 FOR UPDATE OF t; }
step see { SELECT * FROM rst_t ORDER BY k; }

session s3
step agg { UPDATE rst_t t SET v = (SELECT count(*) * 1000 + sum(u.n) FROM rst_u u WHERE u.g <= t.g) WHERE k <= 6 RETURNING *; }
step agw { DELETE FROM rst_t t WHERE (SELECT sum(u.n) FROM rst_u u WHERE u.g <= t.g) > 3 RETURNING *; }
step cte { WITH c AS MATERIALIZED (SELECT k, w FROM rst_s) UPDATE rst_t t SET v = (SELECT sum(w) FROM c WHERE c.k <= t.k + t.g) RETURNING *; }
step cti { WITH c AS MATERIALIZED (SELECT k, w FROM rst_s) DELETE FROM rst_t t USING rst_u u WHERE u.g = t.g AND (SELECT count(*) FROM c WHERE c.k <= t.k) > t.g RETURNING t.*; }
step end { WITH RECURSIVE r(n) AS (SELECT 1 UNION ALL SELECT n + 1 FROM r), c AS MATERIALIZED (SELECT n FROM r WHERE n < 4) UPDATE rst_t t SET v = 9 FROM (SELECT n FROM c LIMIT 3) x WHERE t.k = x.n RETURNING t.k, t.v; }
step nst { UPDATE rst_t t SET v = (SELECT sum(a.w) FROM rst_u u JOIN rst_s a ON a.k <= u.g WHERE u.g <= t.g) FROM rst_s x WHERE x.k = t.k RETURNING t.k, t.v; }

permutation b1 v1 upd c1 see
permutation b1 g1 upd c1 see
permutation b1 k1 upd c1 see
permutation b1 d1 upd c1 see
permutation b1 v1 del c1 see
permutation b1 g1 mrg c1 see
permutation b1 v1 lck c1
permutation b1 k1 lck c1
permutation b1 g1 agg c1 see
permutation b1 g1 agw c1 see
permutation b1 g1 cte c1 see
permutation b1 k1 cte c1 see
permutation b1 v1 cti c1 see
permutation b1 v1 end c1 see
permutation b1 g1 nst c1 see
