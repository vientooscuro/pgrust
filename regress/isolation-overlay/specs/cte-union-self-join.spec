# A WITH query that is a UNION, read by both sides of one hash join. Expected output from PostgreSQL 19.

setup
{
  CREATE TABLE cus_a(id int, g int, f float8, t text); CREATE TABLE cus_b(id int, g int);
  INSERT INTO cus_a SELECT i, i % 7, i % 5, 'k' || i % 6 FROM generate_series(1, 45) i;
  INSERT INTO cus_b SELECT i, 40 + i FROM generate_series(1, 9) i;
  ANALYZE cus_a; ANALYZE cus_b;
}

teardown
{
  DROP TABLE cus_a, cus_b;
}

session s
step hash	{ SET enable_mergejoin = off; SET enable_nestloop = off; }
step int	{ WITH w AS MATERIALIZED (SELECT id FROM cus_a UNION SELECT g FROM cus_b) SELECT count(*), sum(b.id) FROM w b JOIN w c ON b.id = c.id; }
step const	{ WITH w AS MATERIALIZED (SELECT f FROM cus_a UNION SELECT 77) SELECT count(*), sum(b.f) FROM w b JOIN w c ON b.f = c.f; }
step three	{ WITH w AS MATERIALIZED (SELECT g FROM cus_a UNION SELECT id FROM cus_b UNION SELECT 100) SELECT count(*), sum(c.g) FROM w b LEFT JOIN w c ON b.g = c.g + 1; }
step semi	{ WITH w AS (SELECT t FROM cus_a UNION SELECT 'z') SELECT count(*), max(t) FROM w b WHERE EXISTS (SELECT FROM w c WHERE c.t = b.t); }
step dist	{ WITH w AS MATERIALIZED (SELECT DISTINCT g FROM (SELECT g FROM cus_a UNION ALL SELECT id FROM cus_b) z) SELECT count(*), sum(b.g) FROM w b JOIN w c ON b.g = c.g; }

permutation hash int const three semi dist
