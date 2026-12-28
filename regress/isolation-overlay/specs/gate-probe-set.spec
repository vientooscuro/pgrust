# A subquery without a table whose condition looks into a hashed set of the outer row's values: each outer row's own set is
# read, not the last one's. The expected output is what PostgreSQL 19 printed.

setup
{
  CREATE TABLE gps_a(id int, g int, n numeric);
  INSERT INTO gps_a VALUES (1, 9, 1.5), (2, 5, 2), (3, 3, NULL), (4, NULL, 0.1), (5, 5, 3);
  CREATE TABLE gps_s(id int, g int); INSERT INTO gps_s SELECT i, i % 4 FROM generate_series(1, 6) i;
  ANALYZE gps_a; ANALYZE gps_s;
}

teardown
{
  DROP TABLE gps_a, gps_s;
}

session s
step ne		{ SELECT id, EXISTS (SELECT WHERE g <> ANY (SELECT id)) FROM gps_a a ORDER BY 1; }
step num	{ SELECT id, EXISTS (SELECT WHERE n <> ANY (SELECT floor(n))) FROM gps_a a ORDER BY 1; }
step case	{ SELECT id, EXISTS (SELECT WHERE CASE WHEN g = 5 THEN id END = ANY (SELECT id)) FROM gps_a a ORDER BY 1; }
step tab	{ SELECT id, EXISTS (SELECT WHERE CASE WHEN g = 5 THEN id END = ANY (SELECT id FROM gps_s s WHERE s.id = a.id)) FROM gps_a a ORDER BY 1; }
step notin	{ SELECT id, (SELECT a.g WHERE a.g NOT IN (SELECT s.g FROM gps_s s WHERE s.id > a.id OFFSET 0)) FROM gps_a a ORDER BY 1; }
step from	{ SELECT id, (SELECT max(t.g) FROM gps_s t WHERE a.g NOT IN (SELECT s.g FROM gps_s s WHERE s.id > a.id OFFSET 0)) FROM gps_a a ORDER BY 1; }

permutation ne num case tab notin from
