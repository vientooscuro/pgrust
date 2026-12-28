# A recursive term that joins a table is read in growing batches: an error of a row read ahead is raised where PostgreSQL's
# reader comes to it, or not at all, and a reader that stops early ends an endless recursion.
# The expected output is what PostgreSQL 19 printed.

setup
{
  CREATE TABLE ra_e(a int, b int);
  INSERT INTO ra_e SELECT i, i * 2 FROM generate_series(1, 500) i; INSERT INTO ra_e SELECT i, i * 2 + 1 FROM generate_series(1, 500) i;
  CREATE INDEX ON ra_e(a); ANALYZE ra_e;
  CREATE TABLE ra_one(x int); INSERT INTO ra_one VALUES (1);
}

teardown
{
  DROP TABLE ra_e, ra_one;
}

session s
step tree	{ WITH RECURSIVE r(id, d) AS (SELECT 1, 0 UNION ALL SELECT e.b, d + 1 FROM r JOIN ra_e e ON e.a = r.id) SELECT count(*), max(d), sum(id) FROM r; }
step dist	{ WITH RECURSIVE r(id) AS (SELECT 1 UNION SELECT e.b % 50 + 1 FROM r JOIN ra_e e ON e.a = r.id) SELECT count(*), sum(id) FROM r; }
step two	{ WITH RECURSIVE r(id, d) AS (SELECT 1, 0 UNION ALL SELECT e.b, d + 1 FROM r JOIN ra_e e ON e.a = r.id) SELECT count(*) FROM r x JOIN r y ON x.id = y.id AND x.d = y.d; }
step err	{ WITH RECURSIVE r(n) AS (SELECT 1 UNION ALL SELECT n + 1 FROM r JOIN ra_one ON true WHERE 10 / (200 - n) IS NOT NULL) SELECT count(*) FROM r; }
step stop	{ WITH RECURSIVE r(n) AS (SELECT 1 UNION ALL SELECT n + 1 FROM r JOIN ra_one ON true WHERE 10 / (200 - n) IS NOT NULL) SELECT n FROM r WHERE n % 50 = 0 LIMIT 3; }
step past	{ WITH RECURSIVE r(n) AS (SELECT 1 UNION ALL SELECT n + 1 FROM r JOIN ra_one ON true WHERE 10 / (200 - n) IS NOT NULL) SELECT max(n) FROM (SELECT n FROM r LIMIT 200) x; }
step over	{ WITH RECURSIVE r(n) AS (SELECT 2147483000 UNION ALL SELECT n + 1 FROM r JOIN ra_one ON true) SELECT count(*) FROM r; }
step endless	{ WITH RECURSIVE r(n) AS (SELECT 1 UNION ALL SELECT (n + 1) % 1000 FROM r JOIN ra_one ON true) SELECT sum(n) FROM (SELECT n FROM r LIMIT 5000) x; }
step begin	{ BEGIN; DECLARE ra_c CURSOR FOR WITH RECURSIVE r(n) AS (SELECT 1 UNION ALL SELECT n + 1 FROM r JOIN ra_one ON true WHERE 10 / (20 - n) IS NOT NULL) SELECT n FROM r; }
step f10	{ FETCH 10 FROM ra_c; }
step f15	{ FETCH 15 FROM ra_c; }
step end	{ ROLLBACK; }

permutation tree dist two
permutation err stop past over endless
permutation begin f10 f15 end tree
