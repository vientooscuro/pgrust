# A join run again per outer row whose hash table holds no row this time: the rows its last run spooled are gone. The
# expected output is what PostgreSQL 19 printed.

setup
{
  CREATE TABLE reb_o(id int); INSERT INTO reb_o VALUES (1), (100), (2), (3), (101);
  CREATE TABLE reb_b(id int, a int, y int); INSERT INTO reb_b SELECT i, i % 45, i * 5 % 13 FROM generate_series(1, 90) i;
  CREATE TABLE reb_c(id int, b int, z int); INSERT INTO reb_c SELECT i, i % 95, i * 3 % 17 FROM generate_series(1, 70) i;
  CREATE INDEX ON reb_b(a); CREATE INDEX ON reb_c(b); ANALYZE reb_o; ANALYZE reb_b; ANALYZE reb_c;
}

teardown
{
  DROP TABLE reb_o, reb_b, reb_c;
}

session s
setup		{ SET enable_nestloop = off; SET enable_mergejoin = off; SET enable_seqscan = off; }
step left	{ SELECT o.id, s.* FROM reb_o o LEFT JOIN LATERAL (SELECT i.id k, j.z FROM reb_b i LEFT JOIN reb_c j ON j.b = i.id WHERE i.a = o.id OFFSET 0) s ON true ORDER BY 1, 2, 3; }
step qual	{ SELECT o.id, s.* FROM reb_o o LEFT JOIN LATERAL (SELECT i.id k, j.z FROM reb_b i LEFT JOIN reb_c j ON j.b = i.id WHERE i.a = o.id AND i.y > 6 OFFSET 0) s ON true ORDER BY 1, 2, 3; }
step lim	{ SELECT o.id, s.* FROM reb_o o LEFT JOIN LATERAL (SELECT i.id k, j.z FROM reb_b i LEFT JOIN reb_c j ON j.b = i.id WHERE i.a = o.id LIMIT 5) s ON true ORDER BY 1, 2, 3; }
step full	{ SELECT o.id, s.* FROM reb_o o LEFT JOIN LATERAL (SELECT i.id k, j.id j FROM (SELECT * FROM reb_c WHERE id < 3) j FULL JOIN (SELECT * FROM reb_b WHERE a = o.id) i ON j.b = i.id OFFSET 0) s ON true ORDER BY 1, 2, 3; }
step all	{ SELECT o.id, 2 > ALL (SELECT j.z FROM reb_c j JOIN reb_b i ON j.b = i.id WHERE i.a = o.id) FROM reb_o o ORDER BY 1; }
step union	{ SELECT o.id, s.* FROM reb_o o LEFT JOIN LATERAL (SELECT j.z FROM reb_c j JOIN reb_b i ON j.b = i.id WHERE i.a = o.id UNION ALL SELECT j.z + 1 FROM reb_c j JOIN reb_b i ON j.b = i.id WHERE i.a = o.id ORDER BY 1) s ON true ORDER BY 1, 2; }
step above	{ SELECT o.id, s.* FROM reb_o o JOIN LATERAL (SELECT i.id k, j.z FROM reb_b i LEFT JOIN reb_c j ON j.b = i.id WHERE i.a = o.id AND i.y > 6 OFFSET 0) s ON s.k % 2 = 0 ORDER BY 1, 2, 3; }
step grouped	{ SELECT o.id, count(*), count(DISTINCT s.z), sum(s.k) FROM reb_o o JOIN LATERAL (SELECT i.id k FROM reb_b i WHERE i.a = o.id OR o.id > 99 ORDER BY 1 LIMIT 3) r ON true LEFT JOIN LATERAL (SELECT i.id k, j.z FROM reb_b i LEFT JOIN reb_c j ON j.b = i.id WHERE i.a = o.id AND i.y > 3 OFFSET 0) s ON true GROUP BY 1 ORDER BY 1; }

permutation left qual lim full all union above grouped
