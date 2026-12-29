# A WITH query left without a reader: the join whose condition read it is dropped with a false qual. It is not run.
# Expected output from PostgreSQL 19.

setup
{
  CREATE TABLE cdr_a(id int, b bytea); INSERT INTO cdr_a SELECT i, sha256(i::text::bytea) FROM generate_series(1, 60) i;
  ANALYZE cdr_a;
}

teardown
{
  DROP TABLE cdr_a;
}

session s
step sorted	{ SET enable_hashagg = off; }
step dropped	{ WITH w AS (SELECT DISTINCT b FROM cdr_a) SELECT count(*) FROM cdr_a c JOIN w ON (SELECT c.id FROM w) <= 1 WHERE NULL; }
step limited	{ WITH w AS (SELECT DISTINCT b FROM cdr_a) SELECT 1 FROM cdr_a c JOIN w ON (SELECT c.id FROM w LIMIT 1) = 1 WHERE false LIMIT 3; }
step window	{ WITH w AS (SELECT DISTINCT b FROM cdr_a) SELECT * FROM (SELECT sum(c.id) OVER (PARTITION BY c.id % 3) s, c.id FROM cdr_a c JOIN w ON (SELECT c.id FROM w) <= 1 WHERE NULL) q ORDER BY 1, 2 LIMIT 3; }
step joined	{ WITH w AS (SELECT DISTINCT 1 / (id - id) r FROM cdr_a) SELECT s.id, x.c FROM (SELECT id FROM cdr_a WHERE id < 4) s LEFT JOIN (SELECT b.c FROM (SELECT a.id c FROM cdr_a a WHERE a.id >= (SELECT 1 FROM w) AND a.id > (SELECT 2 FROM w) GROUP BY 1) b WHERE NULL) x ON true ORDER BY 1; }
step other	{ WITH w AS (SELECT DISTINCT 1 / (id - id) r FROM cdr_a), v AS MATERIALIZED (SELECT id FROM cdr_a WHERE id < 4) SELECT v.id, (SELECT max(id) FROM v z WHERE z.id < v.id) m, x.c FROM v LEFT JOIN (SELECT b.c FROM (SELECT a.id c FROM cdr_a a WHERE a.id >= (SELECT 1 FROM w) AND a.id > (SELECT 2 FROM w) GROUP BY 1) b WHERE NULL) x ON true ORDER BY 1; }
step setop	{ WITH w AS (SELECT DISTINCT (id, true) r FROM cdr_a) SELECT 1 FROM cdr_a INTERSECT SELECT b.c FROM (SELECT a.id c FROM cdr_a a JOIN w ON a.id >= (SELECT 1 FROM w) GROUP BY 1) b JOIN w ON NULL; }
step called	{ WITH w AS MATERIALIZED (SELECT DISTINCT 1 / (id - id) r FROM cdr_a) SELECT id, (SELECT max(r) FROM w WHERE w.r > a.id) FROM cdr_a a WHERE id < 3; }
step chain	{ WITH w AS MATERIALIZED (SELECT DISTINCT 1 / (id - id) r FROM cdr_a), v AS MATERIALIZED (SELECT r FROM w) SELECT count(*) FROM cdr_a WHERE id IN (SELECT r FROM v); }
step nested	{ SELECT count(*) FROM (WITH w AS (SELECT DISTINCT 1 / (id - id) r FROM cdr_a) SELECT s.id, x.c FROM cdr_a s LEFT JOIN (SELECT b.c FROM (SELECT a.id c FROM cdr_a a WHERE a.id >= (SELECT 1 FROM w) AND a.id > (SELECT 2 FROM w) GROUP BY 1) b WHERE NULL) x ON true WHERE s.id < 4 OFFSET 0) q; }
step pulled	{ WITH z AS MATERIALIZED (WITH w AS (SELECT DISTINCT 1 / (id - id) r FROM cdr_a) SELECT s.id, x.c FROM cdr_a s LEFT JOIN (SELECT b.c FROM (SELECT a.id c FROM cdr_a a WHERE a.id >= (SELECT 1 FROM w) AND a.id > (SELECT 2 FROM w) GROUP BY 1) b WHERE NULL) x ON true WHERE s.id < 4) SELECT count(*) FROM (SELECT * FROM z LIMIT 2) q; }
step outer	{ SELECT o.id, (SELECT count(*) FROM (WITH w AS (SELECT DISTINCT 1 / (id - id) r FROM cdr_a) SELECT s.id, x.c FROM cdr_a s LEFT JOIN (SELECT b.c FROM (SELECT a.id c FROM cdr_a a WHERE a.id >= (SELECT 1 FROM w) AND a.id > (SELECT 2 FROM w) GROUP BY 1) b WHERE NULL) x ON true WHERE s.id < o.id OFFSET 0) q) FROM cdr_a o WHERE o.id < 4 ORDER BY 1; }

permutation sorted dropped limited window joined other setop called chain nested pulled outer
