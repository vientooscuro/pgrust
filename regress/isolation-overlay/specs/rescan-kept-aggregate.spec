# A grouping set or an aggregate run again per outer row over a hash aggregate no changed parameter reads: PostgreSQL
# keeps that aggregate's table, built inside the first run. Its memory was freed with the first run's own, so the third
# outer row failed ("unsupported execution (kind 2)"). Expected output from PostgreSQL 19.

setup
{
  CREATE TABLE rka_t (q1 int, q2 int); INSERT INTO rka_t SELECT i, i % 40 FROM generate_series(1, 2000) i;
  ANALYZE rka_t;
}

teardown
{
  DROP TABLE rka_t;
}

session s1
setup { SET enable_memoize = off; }
step rollup { SELECT o.v, count(*), sum(s.z), sum(s.n) FROM generate_series(1, 8) o(v) CROSS JOIN LATERAL (SELECT u.a AS z, sum(u.b) + o.v AS n FROM (SELECT q2 AS a, count(*) AS b FROM rka_t GROUP BY 1) u, (SELECT q2 AS a, count(*) AS b FROM rka_t GROUP BY 1) w WHERE w.a = 3 GROUP BY ROLLUP (1)) s GROUP BY 1 ORDER BY 1; }
step sets { SELECT o.v, count(*), sum(s.z), sum(s.n) FROM generate_series(1, 8) o(v) CROSS JOIN LATERAL (SELECT u.a AS z, sum(u.b) + o.v AS n FROM (SELECT q2 AS a, count(*) AS b FROM rka_t GROUP BY 1) u, (SELECT q2 AS a, count(*) AS b FROM rka_t GROUP BY 1) w WHERE w.a = 3 GROUP BY GROUPING SETS ((u.a), (u.b))) s GROUP BY 1 ORDER BY 1; }
step text { SELECT o.v, count(*), min(s.z), max(s.z), sum(s.n) FROM generate_series(1, 8) o(v) CROSS JOIN LATERAL (SELECT u.a AS z, count(*) + o.v AS n FROM (SELECT 'k' || q2 AS a, count(*) AS b FROM rka_t GROUP BY 1) u, (SELECT q2 AS a, count(*) AS b FROM rka_t GROUP BY 1) w WHERE w.a = 3 GROUP BY ROLLUP (1)) s GROUP BY 1 ORDER BY 1; }

permutation rollup sets text
