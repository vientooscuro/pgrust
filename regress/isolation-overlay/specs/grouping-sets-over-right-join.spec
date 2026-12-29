# Grouping sets that read a right or full hash join once for several sets.
# Expected output from PostgreSQL 19.

setup
{
  CREATE TABLE gsr_a(id int, g int, t text); INSERT INTO gsr_a SELECT i, i % 5, 'v' || i FROM generate_series(1, 12) i; ANALYZE gsr_a;
  CREATE TABLE gsr_b(id int, n numeric); INSERT INTO gsr_b SELECT i * 2, i / 2.0 FROM generate_series(1, 9) i; ANALYZE gsr_b;
}

teardown
{
  DROP TABLE gsr_a, gsr_b;
}

session s
step sub	{ SELECT a.g, max(a.id) FILTER (WHERE a.id NOT IN (SELECT id + 100 FROM gsr_a)), count(*) FROM gsr_a a RIGHT JOIN gsr_b b ON a.id = b.id GROUP BY a.g, ROLLUP (a.g) ORDER BY 1, 2, 3; }
step dist	{ SELECT a.g, sum(DISTINCT b.n), count(*) FROM gsr_a a RIGHT JOIN gsr_b b ON a.id = b.id GROUP BY ROLLUP (a.g) ORDER BY 1, 2, 3; }
step full	{ SELECT a.g, count(DISTINCT b.n), count(b.id) FROM gsr_a a FULL JOIN gsr_b b ON a.id = b.id GROUP BY GROUPING SETS ((a.g), (a.g), ()) ORDER BY 1, 2, 3; }
step cube	{ SELECT a.g, b.id % 4 m, sum(DISTINCT b.n), max(a.t) FROM gsr_a a FULL JOIN gsr_b b ON a.id = b.id GROUP BY CUBE (a.g, b.id % 4) ORDER BY 1, 2, 3, 4; }
step fails	{ SELECT a.g, max(1 / (a.id - 6)) FILTER (WHERE a.id NOT IN (SELECT id + 100 FROM gsr_a)) FROM gsr_a a RIGHT JOIN gsr_b b ON a.id = b.id GROUP BY a.g, ROLLUP (a.g); }

permutation sub dist full cube fails
