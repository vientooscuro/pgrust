# A recursive query run again per outer row, its term joined by a merge join to rows that read the outer row: the Sort under
# the merge belongs to the outer row, its reader to the recursion. Built for the first outer row alone, every later row
# read that row's. So did a hashed table a nested loop inside the recursion keeps. A row whose recursion never reads
# the Sort builds none. The plain settings pick the merge join: the size of a recursion's work table is not known.
# Expected output from PostgreSQL 19.

setup
{
  CREATE TABLE ror_o (k int); INSERT INTO ror_o VALUES (1), (2), (3), (4);
  CREATE TABLE ror_b (v int); INSERT INTO ror_b SELECT generate_series(0, 60);
  ANALYZE ror_o; ANALYZE ror_b;
}

teardown
{
  DROP TABLE ror_o, ror_b;
}

session s1
step sorted { SELECT o.k, (WITH RECURSIVE r(n, t) AS (SELECT 0, 'a'::text UNION ALL SELECT r.n + 1, g.t FROM r JOIN (SELECT x r, 's' || x || '_' || o.k t FROM generate_series(0, 9) x ORDER BY x * o.k % 7, x LIMIT 8) g ON g.r = r.n WHERE r.n < 3) SELECT string_agg(t, ',' ORDER BY n, t) FROM r) FROM ror_o o ORDER BY 1; }
step grouped { SELECT o.k, x.* FROM ror_o o CROSS JOIN LATERAL (WITH RECURSIVE r(n, t) AS (SELECT 0, 'a'::text UNION ALL SELECT r.n + 1, g.t FROM r LEFT JOIN (SELECT b.v % 5 r, 'g' || count(*) || '_' || o.k t FROM ror_b b WHERE b.v < 20 + o.k GROUP BY 1) g ON g.r = r.n WHERE r.n < 3) SELECT string_agg(t, ',' ORDER BY n, t) FROM r) x ORDER BY 1; }
step absent { SELECT o.k, (WITH RECURSIVE r(n) AS (SELECT 0 UNION ALL SELECT r.n + 1 FROM r WHERE r.n < 4 AND NOT EXISTS (SELECT 1 FROM (SELECT 'k' || (x % 5) || '_' || o.k t, x % 5 r FROM generate_series(1, 40) x GROUP BY 1, 2) g WHERE g.r = r.n AND g.t LIKE '%1')) SELECT string_agg(n::text, ',' ORDER BY n) FROM r) FROM ror_o o ORDER BY 1; }
step stored { SELECT o.k, x.* FROM ror_o o CROSS JOIN LATERAL (WITH RECURSIVE r(n, t) AS (SELECT 0, 'a'::text UNION ALL (WITH w AS MATERIALIZED (SELECT v % 5 r, 't' || v || '_' || o.k t FROM ror_b WHERE v < 6 + o.k % 3) SELECT r.n + 1, w.t FROM r JOIN w ON w.r = r.n WHERE r.n < 3)) SELECT string_agg(t, ',' ORDER BY n, t) FROM r) x ORDER BY 1; }
step nested { SELECT o.k, x.* FROM ror_o o CROSS JOIN LATERAL (WITH RECURSIVE r(n, t) AS (SELECT 0, 'a'::text UNION SELECT r.n + 1, g.t FROM r LEFT JOIN (SELECT b.v % 5 r, 'g' || count(*) || '_' || o.k t FROM ror_b b WHERE b.v < 20 + o.k GROUP BY 1) g ON g.r >= r.n + 2 WHERE r.n < 3) SELECT string_agg(n || t, ',' ORDER BY n, t) FROM r) x ORDER BY 1; }
step once { WITH w AS MATERIALIZED (SELECT v FROM ror_b) SELECT o.k, (WITH RECURSIVE r(n, t) AS (SELECT 0, 'a'::text UNION ALL SELECT r.n + 1, g.t FROM r JOIN (SELECT v r, 's' || v || '_' || o.k t FROM w ORDER BY v * o.k % 7, v LIMIT 8) g ON g.r = r.n WHERE r.n < 3) SELECT string_agg(t, ',' ORDER BY n, t) FROM r) FROM ror_o o JOIN (SELECT v % 5 m FROM w GROUP BY 1) x ON x.m = o.k ORDER BY 1; }
step skipped { SELECT o.k, (WITH RECURSIVE r(n, t) AS (SELECT CASE WHEN o.k % 2 = 0 THEN 9 ELSE 0 END, 'a'::text UNION ALL SELECT r.n + 1, g.t FROM r JOIN (SELECT x r, 's' || x || '_' || o.k t FROM generate_series(0, 9) x ORDER BY x * o.k % 7, x LIMIT 8) g ON g.r = r.n WHERE r.n < 3) SELECT string_agg(t, ',' ORDER BY n, t) FROM r) FROM generate_series(1, 6) o(k) ORDER BY 1; }
step merge { SET enable_hashjoin = off; SET enable_nestloop = off; }

permutation sorted grouped absent stored once nested skipped merge sorted grouped absent stored once nested skipped
