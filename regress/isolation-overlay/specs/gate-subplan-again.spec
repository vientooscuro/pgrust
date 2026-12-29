# A scalar subquery run again for every outer row: its one-time WHERE clause holds a subquery, and its LIMIT stopped the
# last run inside a set function's rows. Expected output from PostgreSQL 19.

setup
{
  CREATE TABLE gsa_a(id int, g int); INSERT INTO gsa_a SELECT i, nullif(i % 3, 2) FROM generate_series(1, 9) i;
  CREATE TABLE gsa_c(id int); INSERT INTO gsa_c SELECT i FROM generate_series(1, 4) i; ANALYZE gsa_a; ANALYZE gsa_c;
}

teardown
{
  DROP TABLE gsa_a, gsa_c;
}

session s
step all	{ SELECT a.id, 1 >= ALL (SELECT (SELECT 1 FROM generate_series(1, 2) b(v) WHERE a.g = ANY (SELECT a.g FROM gsa_c) LIMIT 1) FROM gsa_c e) FROM gsa_a a ORDER BY id; }
step any	{ SELECT a.id FROM gsa_a a WHERE a.id > ANY (SELECT (SELECT v FROM generate_series(a.id - 1, 20) b(v) WHERE a.g = ANY (SELECT a.g FROM gsa_c) LIMIT 1) FROM gsa_c e) ORDER BY id; }
step in	{ SELECT a.id FROM gsa_a a WHERE a.id IN (SELECT (SELECT v FROM unnest(ARRAY[a.id, 0]) b(v) WHERE a.g = ANY (SELECT a.g FROM gsa_c) LIMIT 1) FROM gsa_c e) ORDER BY id; }
step pages	{ SELECT a.id, 1 >= ALL (SELECT (SELECT v FROM generate_series(1, 5) b(v) WHERE a.g = ANY (SELECT a.g FROM gsa_c) OFFSET 1 LIMIT 1) FROM gsa_c e) FROM gsa_a a ORDER BY id; }

permutation all any in pages
