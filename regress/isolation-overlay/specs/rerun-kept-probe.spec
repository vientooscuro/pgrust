# A FULL or RIGHT join below a node that reads the outer row: the join itself reads none of it, so its probe looked like
# a fill to keep, yet it hands the joined rows on. Expected output from PostgreSQL 19.

setup
{
  CREATE TABLE rkp_a(id int, g int); CREATE TABLE rkp_b(id int, g int); CREATE TABLE rkp_o(id int);
  INSERT INTO rkp_a SELECT i, i % 3 FROM generate_series(1, 8) i;
  INSERT INTO rkp_b SELECT i, i % 3 FROM generate_series(5, 30) i;
  INSERT INTO rkp_o SELECT generate_series(1, 4);
  ANALYZE rkp_a; ANALYZE rkp_b; ANALYZE rkp_o;
}

teardown
{
  DROP TABLE rkp_a, rkp_b, rkp_o;
}

session s
step hash	{ SET enable_mergejoin = off; SET enable_nestloop = on; }
step full	{ SELECT o.id, x.* FROM rkp_o o, LATERAL (SELECT count(*), sum(u), sum(v) FROM (SELECT a.id u, b.id v FROM rkp_a a FULL JOIN rkp_b b ON a.id = b.id OFFSET 0) z WHERE coalesce(u, v) > o.id) x ORDER BY 1; }
step right	{ SELECT o.id, x.* FROM rkp_o o, LATERAL (SELECT count(*), sum(u), sum(v) FROM (SELECT a.id u, b.id v FROM rkp_a a LEFT JOIN rkp_b b ON a.id = b.id OFFSET 0) z WHERE u > o.id) x ORDER BY 1; }
step grouped	{ SELECT o.id, (SELECT string_agg(k || ':' || c, ',' ORDER BY k) FROM (SELECT coalesce(ag, bg) k, count(*) c FROM (SELECT a.g ag, b.g bg, a.id u, b.id v FROM rkp_a a FULL JOIN rkp_b b ON a.id = b.id OFFSET 0) z WHERE coalesce(u, v) > o.id * 5 GROUP BY 1) y) FROM rkp_o o ORDER BY 1; }
step arms	{ SELECT o.id, count(*) FROM rkp_o o, LATERAL (SELECT a.id FROM rkp_a a FULL JOIN rkp_b b ON a.id = b.id UNION SELECT 1000 + o.id) x GROUP BY 1 ORDER BY 1; }

permutation hash full right grouped arms
