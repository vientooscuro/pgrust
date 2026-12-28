# Hashed subqueries over one CTE, probed inside a subquery that runs again for each outer row, some of them first at a
# later run, beside another reader of the CTE. The expected output is what PostgreSQL 19 printed.

setup
{
  CREATE TABLE rsc_src(x int, y int); INSERT INTO rsc_src SELECT i, i % 4 FROM generate_series(1, 8) i;
  CREATE TABLE rsc_t(id int, k int); INSERT INTO rsc_t VALUES (0, 99); INSERT INTO rsc_t SELECT i, i % 4 FROM generate_series(1, 8) i;
  CREATE TABLE rsc_i(k int, a int, b int); INSERT INTO rsc_i SELECT i % 4, i % 6, i % 9 FROM generate_series(1, 60) i;
  ANALYZE rsc_src; ANALYZE rsc_t; ANALYZE rsc_i;
}

teardown
{
  DROP TABLE rsc_src, rsc_t, rsc_i;
}

session s
step scalar	{ WITH w AS MATERIALIZED (SELECT x, y FROM rsc_src WHERE x < 5) SELECT t.id, (SELECT count(*) FROM rsc_i i WHERE i.k = t.k AND (i.a IN (SELECT x FROM w) OR i.b IN (SELECT y FROM w))) FROM rsc_t t ORDER BY 1; }
step late	{ WITH w AS MATERIALIZED (SELECT x, y FROM rsc_src WHERE x < 5) SELECT t.id, (SELECT count(*) FROM rsc_i i WHERE i.k = t.k AND (i.a >= 0 AND t.id < 4 OR i.a IN (SELECT x FROM w) OR i.b IN (SELECT y FROM w))) FROM rsc_t t ORDER BY 1; }
step lateral	{ WITH w AS MATERIALIZED (SELECT x, y FROM rsc_src WHERE x < 5) SELECT t.id, s.* FROM rsc_t t JOIN LATERAL (SELECT count(*), sum(i.a) FROM rsc_i i WHERE i.k = t.k AND (i.a IN (SELECT x FROM w) OR i.b IN (SELECT y FROM w))) s ON true ORDER BY 1; }
step reader	{ WITH w AS MATERIALIZED (SELECT x, y FROM rsc_src WHERE x < 5) SELECT t.id, w.y, (SELECT count(*) FROM rsc_i i WHERE i.k = t.k AND (i.b > 90 OR i.a IN (SELECT x FROM w))) FROM rsc_t t LEFT JOIN w ON w.x = t.id ORDER BY 1; }

permutation scalar late lateral reader
