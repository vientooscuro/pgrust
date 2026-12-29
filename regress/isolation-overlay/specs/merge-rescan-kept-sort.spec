# A merge join run again per outer row, whose inner side sorts another merge join over Sorts no changed parameter reads:
# PostgreSQL sorts those once. Run again at the second row that needed them, they folded into their finished runs and the
# server stopped. The same of a Material the merge reads only as far as it needs (pulled): the aggregate below it ran once
# ahead of the first read and once at it.

setup
{
  CREATE TABLE mk_o (id int); INSERT INTO mk_o VALUES (1), (2), (2), (3), (2);
  CREATE TABLE mk_b (v int); INSERT INTO mk_b VALUES (1), (2), (3), (500), (5000);
  CREATE TABLE mk_x (v int, m int); INSERT INTO mk_x SELECT i % 900, i % 4 FROM generate_series(1, 2000) i;
  CREATE TABLE mk_e (x int); INSERT INTO mk_e VALUES (1), (2);
  CREATE TABLE mk_one (x int); INSERT INTO mk_one VALUES (1); ANALYZE mk_one;
  ANALYZE mk_o; ANALYZE mk_b; ANALYZE mk_x; ANALYZE mk_e;
}

teardown
{
  DROP TABLE mk_one, mk_o, mk_b, mk_x, mk_e;
}

session s1
setup { SET enable_hashjoin = off; SET enable_nestloop = off; }
step anti { SELECT o.id, (SELECT count(*) FROM mk_b b WHERE NOT EXISTS (SELECT 1 FROM (SELECT x.v FROM mk_x x JOIN mk_e e ON e.x = x.m WHERE o.id = 2) a WHERE a.v = b.v)) AS n FROM mk_o o ORDER BY 1; }
step semi { SELECT o.id, (SELECT count(*) FROM mk_b b WHERE EXISTS (SELECT 1 FROM (SELECT x.v FROM mk_x x JOIN mk_e e ON e.x = x.m WHERE o.id < 3) a WHERE a.v = b.v)) AS n FROM mk_o o ORDER BY 1; }
step left { SELECT o.id, (SELECT count(a.v) FROM mk_b b LEFT JOIN (SELECT x.v FROM mk_x x JOIN mk_e e ON e.x = x.m WHERE o.id > 0) a ON a.v = b.v) AS n FROM mk_o o ORDER BY 1; }
step arms { SELECT o.id, (SELECT count(*) FROM mk_b b WHERE NOT EXISTS (SELECT 1 FROM (SELECT x.v FROM mk_x x JOIN mk_e e ON e.x = x.m WHERE o.id = 2 UNION ALL SELECT v FROM mk_x WHERE v < 3) a WHERE a.v = b.v)) AS n FROM mk_o o ORDER BY 1; }
step pulled { RESET enable_nestloop; SELECT count(*), count(t4.b), sum(t1.a) FROM (SELECT nullif(1, 1), u.id FROM mk_o u WHERE u.id < u.id) t0(a, b) RIGHT JOIN (SELECT (u.x IS NULL)::int, count(*) FROM mk_one u GROUP BY 1) t1(a, b) ON true LEFT JOIN LATERAL (SELECT t0.a + 1, count(*) FROM mk_o u WHERE u.id > t1.b GROUP BY 1) t2(a, b) ON true CROSS JOIN LATERAL (SELECT CASE WHEN t1.b > 0 THEN t1.b ELSE 0 END, coalesce(w.c, 0) FROM mk_b u LEFT JOIN (SELECT id AS p, 1 AS c FROM mk_o) w ON u.v = w.p) t3(a, b) LEFT JOIN LATERAL (SELECT nullif(1, 1), (t0.a IS NULL)::int FROM mk_b u OFFSET 0) t4(a, b) ON t0.a = t4.b WHERE t1.b IS NOT NULL; }

permutation anti semi left arms pulled
