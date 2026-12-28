# A subquery's condition on the outer row alone, over an aggregate that runs once: tested at each outer row, not before
# the first is known. The expected output is what PostgreSQL 19 printed.

setup
{
  CREATE TABLE gor_a(id int, g int, t text, n numeric);
  INSERT INTO gor_a VALUES (1, 2, 'a', 1), (2, 6, NULL, 2), (3, 5, 'abc', NULL), (4, NULL, 'b', 1.0), (5, 5, NULL, 3);
  CREATE TABLE gor_s(id int, g int); INSERT INTO gor_s SELECT i, i % 3 FROM generate_series(1, 8) i;
  ANALYZE gor_a; ANALYZE gor_s;
}

teardown
{
  DROP TABLE gor_a, gor_s;
}

session s
step int	{ SELECT id, (SELECT c FROM (SELECT count(*) c FROM gor_s) w WHERE a.g = 5 ORDER BY c) FROM gor_a a ORDER BY 1; }
step isnull	{ SELECT id, (SELECT c FROM (SELECT count(*) c FROM gor_s) w WHERE a.g IS NULL ORDER BY c) FROM gor_a a ORDER BY 1; }
step text	{ SELECT id, (SELECT c FROM (SELECT count(*) c FROM gor_s) w WHERE a.t LIKE 'a%' ORDER BY c) FROM gor_a a ORDER BY 1; }
step num	{ SELECT id, (SELECT c FROM (SELECT max(id) c FROM gor_s) w WHERE a.n = 1 ORDER BY c) FROM gor_a a ORDER BY 1; }
step lateral	{ SELECT a.id, x.c FROM gor_a a LEFT JOIN LATERAL (SELECT c FROM (SELECT count(*) c FROM gor_s) w WHERE a.g = 5 ORDER BY c) x ON true ORDER BY 1; }
step limit	{ SELECT a.id, x.c FROM gor_a a LEFT JOIN LATERAL (SELECT c FROM (SELECT id c FROM gor_s ORDER BY g, id OFFSET 2) w WHERE a.g = 5 ORDER BY c LIMIT 1) x ON true ORDER BY 1; }
step init	{ SELECT id, (SELECT c FROM (SELECT count(*) c FROM gor_s) w WHERE (SELECT max(g) FROM gor_s) = 2 ORDER BY c) FROM gor_a a ORDER BY 1; }

permutation int isnull text num lateral limit init
