# One grouping set planned as a query of its own: what it reads of the levels above it (a CTE, a LATERAL row) is one level
# further up, not two. The expected output is what PostgreSQL 19 printed.

setup
{
  CREATE TABLE goa_s(id int, g int); INSERT INTO goa_s SELECT i, i % 3 FROM generate_series(1, 8) i;
  CREATE TABLE goa_t(id int, g int); INSERT INTO goa_t SELECT i, i % 5 FROM generate_series(1, 20) i;
  ANALYZE goa_s; ANALYZE goa_t;
}

teardown
{
  DROP TABLE goa_s, goa_t;
}

session s
step cte	{ WITH w AS MATERIALIZED (SELECT id x FROM goa_s) SELECT sum(x) FROM w GROUP BY (); }
step sub	{ WITH w AS MATERIALIZED (SELECT id x FROM goa_s) SELECT sum((SELECT max(x) FROM w)) FROM goa_s GROUP BY (); }
step deep	{ WITH w AS MATERIALIZED (SELECT id x FROM goa_s) SELECT sum(id) FILTER (WHERE (SELECT max(b) FROM (SELECT x b FROM w OFFSET 0) z) > 0) FROM goa_s GROUP BY (); }
step lateral	{ SELECT s.id, q.x FROM goa_s s, LATERAL (SELECT sum(t.id) x FROM goa_t t WHERE t.g = s.g GROUP BY () OFFSET 0) q ORDER BY 1; }
step one	{ SELECT s.id, q.* FROM goa_s s, LATERAL (SELECT t.g, sum(t.id + s.id) x FROM goa_t t WHERE t.g = s.g GROUP BY GROUPING SETS ((t.g)) OFFSET 0) q ORDER BY 1, 2; }
step two	{ SELECT s.id, q.* FROM goa_s s, LATERAL (SELECT t.g, sum(t.id + s.id) x FROM goa_t t WHERE t.g = s.g GROUP BY ROLLUP (t.g) OFFSET 0) q ORDER BY 1, 2; }
step rcte	{ WITH RECURSIVE r(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM r WHERE i < 4) SELECT sum((SELECT count(*) FROM r WHERE i <= s.g)) FROM goa_s s GROUP BY (); }

permutation cte sub deep lateral one two rcte
