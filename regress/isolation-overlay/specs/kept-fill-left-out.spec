# A subquery's hashed group is kept across the outer rows when running it again would call a VOLATILE function again. Under
# a hash join whose hashed side is empty for the first outer row it is never read there; it was then taken as filled, and
# every later row read an empty table. Expected output from PostgreSQL 19.

setup
{
  CREATE TABLE kflo_o (k int); INSERT INTO kflo_o VALUES (1), (2), (3), (4);
  CREATE TABLE kflo_b (v int); INSERT INTO kflo_b SELECT generate_series(0, 60);
  CREATE SEQUENCE kflo_s;
  ANALYZE kflo_o; ANALYZE kflo_b;
}

teardown
{
  DROP TABLE kflo_o, kflo_b; DROP SEQUENCE kflo_s;
}

session s1
step joined { SELECT o.k, (SELECT string_agg(z::text, ',' ORDER BY z::text) FROM (SELECT a.v, h.c FROM (SELECT v % 7 v FROM kflo_b WHERE v < 10 * (o.k - 1) GROUP BY 1) a LEFT JOIN (SELECT v % 5 m, sum(nextval('kflo_s')) c FROM kflo_b GROUP BY 1) h ON h.m = a.v) z) FROM kflo_o o ORDER BY 1; }
step late { SELECT o.k, x.* FROM kflo_o o CROSS JOIN LATERAL (SELECT count(c), sum(c) FROM (SELECT v % 7 v FROM kflo_b WHERE v < 10 * (o.k - 2) GROUP BY 1) a LEFT JOIN (SELECT v % 5 m, sum(nextval('kflo_s')) c FROM kflo_b GROUP BY 1) h ON h.m = a.v) x ORDER BY 1; }
step calls { SELECT last_value FROM kflo_s; }

permutation joined calls late calls
