# The inner of a merge join, sorted again for every outer row, reads a sort that is filled once and kept.
# Expected output from PostgreSQL 19.

setup
{
  CREATE TABLE rlf_a(id int, g int, t text); INSERT INTO rlf_a SELECT i, i % 4, 't' || i % 7 FROM generate_series(1, 8) i;
  CREATE TABLE rlf_d(id int PRIMARY KEY, t text); INSERT INTO rlf_d SELECT i, repeat('x', 300) FROM generate_series(1, 2000) i;
  ANALYZE rlf_a; ANALYZE rlf_d;
}

teardown
{
  DROP TABLE rlf_a, rlf_d;
}

session s
setup		{ SET enable_hashjoin = off; SET enable_nestloop = off; }
step kept	{ SELECT a.id, x.* FROM rlf_a a, LATERAL (SELECT b.id b FROM (SELECT * FROM (SELECT * FROM rlf_a WHERE id < 6 ORDER BY g OFFSET 0) q WHERE g <> a.g OFFSET 0) b JOIN rlf_d d ON b.id = d.id ORDER BY b.t) x WHERE a.id < 5 ORDER BY 1, 2; }
step merges	{ SELECT a.id, x.* FROM rlf_a a, LATERAL (SELECT b.id b, c.id c FROM rlf_a b JOIN rlf_d c ON b.g = c.id JOIN rlf_d d ON b.id = d.id WHERE c.id <> a.g AND b.id < 7 ORDER BY b.t, c.id) x WHERE a.id < 5 ORDER BY 1, 2, 3; }
step scalar	{ SELECT a.id, (SELECT sum(c) FROM (SELECT b.id b, c.id c FROM rlf_a b JOIN rlf_d c ON b.g = c.id JOIN rlf_d d ON b.id = d.id WHERE c.id <> a.g ORDER BY b.t, c.id OFFSET 1) x) FROM rlf_a a WHERE a.id < 9 ORDER BY 1; }
step held	{ SELECT a.id, x.* FROM rlf_a a, LATERAL (SELECT b.id b FROM (SELECT * FROM (SELECT l.* FROM (SELECT * FROM rlf_a WHERE id > 999) l JOIN (SELECT id FROM rlf_a ORDER BY g, t LIMIT (SELECT -1)) r ON l.id = r.id ORDER BY l.g OFFSET 0) q WHERE g <> a.g OFFSET 0) b JOIN rlf_d d ON b.id = d.id ORDER BY b.t) x WHERE a.id < 5; }
step hash	{ SET enable_hashjoin = on; SET enable_mergejoin = off; }
step sorted	{ SET enable_incremental_sort = off; }

permutation kept merges scalar sorted kept merges scalar held hash held
