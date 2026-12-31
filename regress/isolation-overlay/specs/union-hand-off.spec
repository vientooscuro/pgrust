# A UNION whose arms fill one table, the first past its share of a small work_mem: the records left in memory had no place beside
# the file it had begun, and the statement failed. The share is small enough only with a subquery that sorts and groups per row.
# Expected output from PostgreSQL 19.
setup
{
  CREATE TABLE uha_a (id int, k int, g int, t text); INSERT INTO uha_a SELECT i, ((i::bigint * 7919) % 30011)::int, i % 61, repeat(chr(97 + i % 26), 20 + i % 7 * 30) || i % 5003 FROM generate_series(1, 300000) i; CREATE INDEX ON uha_a (g);
  CREATE TABLE uha_b (id int, k int, g int, t text); INSERT INTO uha_b SELECT i, ((i::bigint * 104729) % 30011)::int, i % 47, repeat(chr(65 + i % 26), 15 + i % 5 * 25) || i % 997 FROM generate_series(1, 60000) i;
  CREATE TABLE uha_s (a int, b int); INSERT INTO uha_s SELECT i % 9, i % 43 FROM generate_series(1, 300) i; CREATE INDEX ON uha_s (a);
  ANALYZE uha_a; ANALYZE uha_b; ANALYZE uha_s;
}
teardown { DROP TABLE uha_a, uha_b, uha_s; }

session s
setup { SET max_parallel_workers_per_gather = 4; SET parallel_setup_cost = 0; SET parallel_tuple_cost = 0; SET min_parallel_table_scan_size = 0; }
step m256 { SET work_mem = '256kB'; }
step m512 { SET work_mem = '512kB'; }

step m4096 { SET work_mem = '4MB'; }
step distinctrows { SELECT q.id, q.k, (SELECT x.b FROM (SELECT DISTINCT ON (b % 3) b % 3 m, b FROM uha_s s WHERE s.a = q.k % 9 ORDER BY 1, b DESC) x ORDER BY x.b LIMIT 1) b FROM (SELECT id, k, g, t FROM uha_a WHERE g BETWEEN 14 AND 47 AND id % 6 = 5 UNION SELECT id + 400000, k, g, t FROM uha_b WHERE id % 9 = 1) q WHERE (SELECT x.b FROM (SELECT DISTINCT ON (b % 3) b % 3 m, b FROM uha_s s WHERE s.a = q.k % 9 ORDER BY 1, b DESC) x ORDER BY x.b LIMIT 1) + q.id % 1999 = 45 ORDER BY 1; }
step groupedrows { SELECT q.id, q.k, (SELECT x.b FROM (SELECT b % 3 m, max(b) b FROM uha_s s WHERE s.a = q.k % 9 GROUP BY 1) x ORDER BY x.b LIMIT 1) b FROM (SELECT id, k, g, t FROM uha_a WHERE g BETWEEN 14 AND 47 AND id % 6 = 5 UNION SELECT id + 400000, k, g, t FROM uha_b WHERE id % 9 = 1) q WHERE (SELECT x.b FROM (SELECT b % 3 m, max(b) b FROM uha_s s WHERE s.a = q.k % 9 GROUP BY 1) x ORDER BY x.b LIMIT 1) + q.id % 1999 = 45 ORDER BY 1; }
step fewerrows { SELECT q.id, q.k, (SELECT x.b FROM (SELECT DISTINCT ON (b % 3) b % 3 m, b FROM uha_s s WHERE s.a = q.k % 9 ORDER BY 1, b DESC) x ORDER BY x.b LIMIT 1) b FROM (SELECT id, k, g, t FROM uha_a WHERE g BETWEEN 14 AND 47 AND id % 6 <> 1 AND id % 5 = 2 UNION SELECT id + 400000, k, g, t FROM uha_b WHERE id % 9 = 1) q WHERE (SELECT x.b FROM (SELECT DISTINCT ON (b % 3) b % 3 m, b FROM uha_s s WHERE s.a = q.k % 9 ORDER BY 1, b DESC) x ORDER BY x.b LIMIT 1) + q.id % 1999 = 45 ORDER BY 1; }
step halfrows { SELECT q.id, q.k, (SELECT x.b FROM (SELECT b % 3 m, max(b) b FROM uha_s s WHERE s.a = q.k % 9 GROUP BY 1) x ORDER BY x.b LIMIT 1) b FROM (SELECT id, k, g, t FROM uha_a WHERE g BETWEEN 14 AND 47 AND id % 12 = 5 UNION SELECT id + 400000, k, g, t FROM uha_b WHERE id % 9 = 1) q WHERE (SELECT x.b FROM (SELECT b % 3 m, max(b) b FROM uha_s s WHERE s.a = q.k % 9 GROUP BY 1) x ORDER BY x.b LIMIT 1) + q.id % 1999 = 45 ORDER BY 1; }
step whole { SELECT count(*), sum(id), sum(b), count(DISTINCT id) FROM (SELECT q.id, q.k, (SELECT x.b FROM (SELECT b % 3 m, max(b) b FROM uha_s s WHERE s.a = q.k % 9 GROUP BY 1) x ORDER BY x.b LIMIT 1) b FROM (SELECT id, k, g, t FROM uha_a WHERE g BETWEEN 14 AND 47 AND id % 6 = 5 UNION SELECT id + 400000, k, g, t FROM uha_b WHERE id % 9 = 1) q OFFSET 0) r; }

permutation m256 distinctrows groupedrows fewerrows halfrows m512 distinctrows groupedrows fewerrows halfrows whole m4096 distinctrows groupedrows fewerrows halfrows
