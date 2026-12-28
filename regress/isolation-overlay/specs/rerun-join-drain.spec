# A hash join run again for each outer row whose build side's unmatched (or marked) rows are read after its probe, beside
# hashed subqueries of the outer rows: right, full, right anti and right semi joins, in a lateral subquery, a scalar
# subquery, an EXISTS and a Memoize miss. The expected output is what PostgreSQL 19 printed.

setup
{
  CREATE TABLE rjd_a(id int, g int, x int); CREATE TABLE rjd_b(id int, a int, y int); CREATE TABLE rjd_c(id int, b int, z int);
  INSERT INTO rjd_a SELECT i, i % 5, nullif(i * 7 % 11, 3) FROM generate_series(1, 40) i;
  INSERT INTO rjd_b SELECT i, i % 45, nullif(i * 5 % 13, 4) FROM generate_series(1, 90) i;
  INSERT INTO rjd_c SELECT i, i % 95, i * 3 % 17 FROM generate_series(1, 70) i;
  CREATE INDEX ON rjd_b(a); CREATE INDEX ON rjd_c(b); CREATE UNIQUE INDEX ON rjd_a(id); ANALYZE rjd_a; ANALYZE rjd_b; ANALYZE rjd_c;
}

teardown
{
  DROP TABLE rjd_a, rjd_b, rjd_c;
}

session s
setup		{ SET enable_mergejoin = off; }
step right	{ SELECT o.id, s.* FROM rjd_a o JOIN LATERAL (SELECT i.id k, j.z FROM rjd_b i LEFT JOIN rjd_c j ON j.b = i.id WHERE i.a = o.id OFFSET 0) s ON true WHERE o.id BETWEEN 26 AND 29 AND (o.g IN (SELECT y FROM rjd_b) OR o.id = 3) ORDER BY 1, 2; }
step full	{ SELECT o.id, s.* FROM rjd_a o JOIN LATERAL (SELECT i.id k, j.id FROM (SELECT * FROM rjd_b WHERE a = o.id) i FULL JOIN (SELECT * FROM rjd_c WHERE id < o.g) j ON j.b = i.id OFFSET 0) s ON true WHERE o.id BETWEEN 26 AND 29 AND (o.g IN (SELECT y FROM rjd_b) OR o.id = 3) ORDER BY 1, 2, 3; }
step anti	{ SELECT o.id, s.* FROM rjd_a o JOIN LATERAL (SELECT i.id k FROM rjd_b i WHERE i.a = o.id AND NOT EXISTS (SELECT 1 FROM rjd_c j WHERE j.b = i.id) OFFSET 0) s ON true WHERE o.id BETWEEN 26 AND 29 AND (o.g IN (SELECT y FROM rjd_b) OR o.id = 3) ORDER BY 1, 2; }
step semi	{ SELECT o.id, s.* FROM rjd_a o JOIN LATERAL (SELECT i.id k FROM rjd_b i WHERE i.a = o.id AND EXISTS (SELECT 1 FROM rjd_c j WHERE j.b = i.id) OFFSET 0) s ON true WHERE o.id BETWEEN 26 AND 29 AND (o.g IN (SELECT y FROM rjd_b) OR o.id = 3) ORDER BY 1, 2; }
step scalar	{ SELECT o.id, (SELECT string_agg(coalesce(j.z, -1)::text, ',' ORDER BY i.id) FROM rjd_b i LEFT JOIN rjd_c j ON j.b = i.id WHERE i.a = o.id) FROM rjd_a o WHERE o.id BETWEEN 26 AND 29 AND (o.g IN (SELECT y FROM rjd_b) OR o.id = 3) ORDER BY 1; }
step exists	{ SELECT o.id FROM rjd_a o WHERE EXISTS (SELECT 1 FROM rjd_b i LEFT JOIN rjd_c j ON j.b = i.id WHERE i.a = o.id AND i.id > 70 AND j.z IS NULL OFFSET 0) AND (o.g IN (SELECT y FROM rjd_b) OR o.id = 3) ORDER BY 1; }
step memo	{ SELECT o.id, s.* FROM rjd_a o JOIN LATERAL (SELECT i.id k, j.z FROM rjd_b i LEFT JOIN rjd_c j ON j.b = i.id WHERE i.a = o.g OFFSET 0) s ON true WHERE o.id < 12 AND (o.g IN (SELECT y FROM rjd_b) OR o.id = 3) ORDER BY 1, 2; }
step two	{ SET enable_seqscan = off; SET enable_hashjoin = off; SELECT o.id, o.g, s0.*, s1.* FROM rjd_a o JOIN LATERAL (SELECT i.id k1, j.z v1 FROM rjd_b i LEFT JOIN rjd_c j ON j.b = i.id WHERE i.a = o.g OFFSET 0) s0 ON true JOIN LATERAL (SELECT i.id k2 FROM rjd_b i WHERE i.a = o.g AND coalesce(i.y, 0) < 28 ORDER BY i.id LIMIT 1) s1 ON s1.k2 % 2 = 0 WHERE (o.g IN (SELECT y FROM rjd_b) OR o.id IN (SELECT b FROM rjd_c)) AND o.x > 6 ORDER BY 1, 2, 3, 4, 5 LIMIT 6; }

permutation right full anti semi scalar exists memo two
