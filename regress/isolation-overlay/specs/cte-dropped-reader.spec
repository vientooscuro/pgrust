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

permutation sorted dropped limited window
