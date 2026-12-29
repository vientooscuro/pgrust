# A WITH query read a few rows at a time holds a hash join whose build fails on a negative LIMIT: the error is raised when a
# row reaches the join, and not at all when none does. Expected output from PostgreSQL 19.

setup
{
  CREATE TABLE phb_a(id int, g int, t text); INSERT INTO phb_a SELECT i, i % 5, repeat('x', i) FROM generate_series(1, 40) i; ANALYZE phb_a;
}

teardown
{
  DROP TABLE phb_a;
}

session s
setup		{ SET enable_nestloop = off; SET enable_mergejoin = off; }
step fails	{ WITH z AS MATERIALIZED (SELECT a.id FROM phb_a a JOIN (SELECT id FROM phb_a ORDER BY g, t LIMIT (SELECT -1)) b ON a.id = b.id) SELECT count(*) FROM (SELECT 1 FROM z LIMIT 1) y; }
step norow	{ WITH z AS MATERIALIZED (SELECT a.id FROM (SELECT * FROM phb_a WHERE id > 999) a JOIN (SELECT id FROM phb_a ORDER BY g, t LIMIT (SELECT -1)) b ON a.id = b.id) SELECT count(*) FROM (SELECT 1 FROM z LIMIT 1) y; }
step fine	{ WITH z AS MATERIALIZED (SELECT a.id FROM phb_a a JOIN (SELECT id FROM phb_a ORDER BY g, t LIMIT (SELECT 3)) b ON a.id = b.id) SELECT count(*) FROM (SELECT 1 FROM z LIMIT 2) y; }

permutation fails norow fine
