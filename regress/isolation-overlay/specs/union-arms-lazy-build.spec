# A hash join whose outer is a union: no row of the first arm reaches the join, so a later arm's first row starts the
# build, which may fail. Expected output from PostgreSQL 19.

setup
{
  CREATE TABLE ual_p(id int, g int, n numeric) PARTITION BY RANGE (id);
  CREATE TABLE ual_p1 PARTITION OF ual_p FOR VALUES FROM (0) TO (10);
  CREATE TABLE ual_p2 PARTITION OF ual_p FOR VALUES FROM (10) TO (20);
  CREATE TABLE ual_p3 PARTITION OF ual_p FOR VALUES FROM (20) TO (99);
  INSERT INTO ual_p SELECT i, i % 4, i / 2.0 FROM generate_series(1, 30) i;
  CREATE TABLE ual_e(id int, g int); INSERT INTO ual_e SELECT i, 100 + i FROM generate_series(1, 5) i;
  ANALYZE ual_p; ANALYZE ual_e;
}

teardown
{
  DROP TABLE ual_p, ual_e;
}

session s
setup		{ SET enable_material = off; SET enable_mergejoin = off; SET enable_hashjoin = off; SET enable_seqscan = off; }
step joined	{ WITH w AS NOT MATERIALIZED (SELECT a.id c FROM ual_p a JOIN ual_e b ON a.id = b.g UNION ALL SELECT c.g FROM ual_p c) SELECT 1 FROM w x JOIN w y ON x.c = y.c UNION SELECT 2 ORDER BY 1; }
step outer	{ WITH w AS NOT MATERIALIZED (SELECT a.id c FROM ual_p a JOIN ual_e b ON a.id = b.g UNION ALL SELECT c.g FROM ual_p c) SELECT x.c, count(*) FROM w x RIGHT JOIN w y ON x.c = y.c GROUP BY 1 ORDER BY 1; }
step ends	{ WITH w AS NOT MATERIALIZED (SELECT a.id c, a.n FROM ual_p a JOIN ual_e b ON a.id = b.g UNION ALL SELECT c.g, c.n FROM ual_p c) SELECT sum(x.n), max(y.n), count(*) FROM w x LEFT JOIN w y ON x.c = y.c AND 10 / (y.c + 1) > 0 UNION ALL SELECT 0, 0, 0 ORDER BY 3; }
step fails	{ WITH w AS NOT MATERIALIZED (SELECT a.id c FROM ual_p a JOIN ual_e b ON a.id = b.g UNION ALL SELECT c.g FROM ual_p c) SELECT count(*), sum(y.d) FROM w x LEFT JOIN (SELECT 1 / (c - 2) d, c FROM w OFFSET 0) y ON x.c = y.c; }
step cte	{ SET enable_nestloop = off; SET enable_hashjoin = on; WITH w AS MATERIALIZED (SELECT id, g FROM ual_e) SELECT count(*), sum(y.d) FROM (SELECT id FROM ual_e WHERE id < 0 UNION ALL SELECT max(id) FROM w GROUP BY g UNION ALL SELECT id FROM ual_e) x LEFT JOIN (SELECT id, 10 / (id - 1000) d FROM w OFFSET 0) y ON x.id = y.id; }
step ctelast	{ WITH w AS MATERIALIZED (SELECT id, g FROM ual_p) SELECT count(*), sum(y.d) FROM (SELECT id FROM ual_e WHERE id < 0 UNION ALL SELECT id FROM ual_e WHERE g < 0 UNION ALL SELECT id FROM ual_e) x LEFT JOIN (SELECT id, 10 / (id - 1000) d FROM w OFFSET 0) y ON x.id = y.id; }

permutation joined outer ends fails cte ctelast
