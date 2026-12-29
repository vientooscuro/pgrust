# A recursion whose generations hold one row, or come down to one: a counter that ends, that raises, that a LIMIT stops
# before it raises, a UNION that comes round, one a timeout ends, and one that starts again for each outer row. The expected output is what
# PostgreSQL 19 printed.

setup
{
  CREATE TABLE ror_a(id int); INSERT INTO ror_a VALUES (1), (2), (3);
}

teardown
{
  DROP TABLE ror_a;
}

session s
step count	{ WITH RECURSIVE r(n) AS (SELECT 1 UNION ALL SELECT n + 1 FROM r WHERE n < 5000) SELECT count(*), sum(n), max(n) FROM r; }
step order	{ WITH RECURSIVE r(n, d) AS (SELECT 100, 0 UNION ALL SELECT n - 7, d + 1 FROM r WHERE n > 60) SELECT * FROM r; }
step raise	{ WITH RECURSIVE r(n) AS (SELECT 2147483640 UNION ALL SELECT n + 1 FROM r) SELECT count(*) FROM r; }
step before	{ WITH RECURSIVE r(n) AS (SELECT 2147483640 UNION ALL SELECT n + 1 FROM r) SELECT * FROM r LIMIT 8; }
step round	{ WITH RECURSIVE r(n) AS (SELECT 1 UNION SELECT n * 3 % 7 FROM r) SELECT * FROM r; }
step seeds	{ WITH RECURSIVE r(n) AS (VALUES (1), (6), (9) UNION ALL SELECT n + 1 FROM r WHERE n < 10) SELECT * FROM r; }
step null	{ WITH RECURSIVE r(n) AS (SELECT 3 UNION ALL SELECT nullif(n, 1) - 1 FROM r WHERE n IS NOT NULL) SELECT * FROM r; }
step timeout	{ SET statement_timeout = '700ms'; }
step endless	{ WITH RECURSIVE r(n) AS (SELECT 1 UNION ALL SELECT n + 1 FROM r WHERE regexp_count(repeat('ab', 1000000 + n % 2), 'a') > 0) SELECT count(*) FROM r; }
step notime	{ RESET statement_timeout; }
step divide	{ WITH RECURSIVE r(n) AS (SELECT 5 UNION ALL SELECT 10 / (n - 1) - 1 FROM r) SELECT * FROM r LIMIT 3; }
step hosterr	{ WITH RECURSIVE r(n) AS (SELECT 3::numeric UNION ALL SELECT n - 1 FROM r WHERE 1 / n > 0) SELECT * FROM r; }
step hosterr_in	{ WITH RECURSIVE r(n) AS (SELECT 3 UNION ALL SELECT n - 1 FROM r WHERE sqrt(n - 1.0::float8) >= 0) SELECT * FROM r; }
step hosterr_cut	{ WITH RECURSIVE r(n) AS (SELECT 3 UNION ALL SELECT n - 1 FROM r WHERE sqrt(n - 1.0::float8) >= 0) SELECT * FROM r LIMIT 4; }
step again	{ SELECT a.id, s.* FROM ror_a a CROSS JOIN LATERAL (WITH RECURSIVE r(n) AS (SELECT a.id UNION ALL SELECT n * 2 FROM r WHERE n < 20) SELECT count(*), sum(n) FROM r) s ORDER BY 1; }
step open	{ BEGIN; DECLARE c CURSOR FOR WITH RECURSIVE r(n) AS (SELECT 2147483645 UNION ALL SELECT n + 1 FROM r) SELECT * FROM r; }
step two	{ FETCH 2 FROM c; }
step past	{ FETCH 2 FROM c; }
step end	{ ROLLBACK; }

permutation count order raise before round seeds null timeout endless notime divide hosterr hosterr_in hosterr_cut again open two past end
