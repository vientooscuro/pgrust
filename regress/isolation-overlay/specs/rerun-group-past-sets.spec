# Groups of a LATERAL subquery that runs again for each outer row, in a pipeline whose hashed subqueries are built at their
# first probe, before and after the group among what it reads. The expected output is what PostgreSQL 19 printed.

setup
{
  CREATE TABLE rgp_a(id int, g int); INSERT INTO rgp_a SELECT i, i % 4 FROM generate_series(1, 8) i;
  CREATE TABLE rgp_b(id int, a int, y int, t text); INSERT INTO rgp_b SELECT i, i % 10, nullif(i % 5, 3), 'k' || i % 3 FROM generate_series(1, 40) i;
  CREATE TABLE rgp_c(b int, z int); INSERT INTO rgp_c SELECT i % 7, i % 3 FROM generate_series(1, 20) i;
  ANALYZE rgp_a; ANALYZE rgp_b; ANALYZE rgp_c;
}

teardown
{
  DROP TABLE rgp_a, rgp_b, rgp_c;
}

session s
step hashed	{ SELECT o.id, s.* FROM rgp_a o JOIN LATERAL (SELECT i.y, count(*) FROM rgp_b i WHERE i.a = o.id GROUP BY i.y) s ON true WHERE (o.g IN (SELECT y FROM rgp_b) OR o.id IN (SELECT b FROM rgp_c)) ORDER BY 1, 2; }
step distinct	{ SELECT o.id, s.* FROM rgp_a o LEFT JOIN LATERAL (SELECT DISTINCT i.t FROM rgp_b i WHERE i.a = o.g) s ON true WHERE (o.id IN (SELECT b FROM rgp_c) OR o.g IN (SELECT z FROM rgp_c)) AND (o.g IN (SELECT y FROM rgp_b) OR o.id % 2 = 0) ORDER BY 1, 2; }
step two	{ SELECT o.id, s.y, s.n, p.t, p.m FROM rgp_a o JOIN LATERAL (SELECT i.y, count(*) n FROM rgp_b i WHERE i.a = o.id GROUP BY i.y) s ON true LEFT JOIN LATERAL (SELECT i.t, max(i.y) m FROM rgp_b i WHERE i.a = o.g AND i.y IN (SELECT z FROM rgp_c) GROUP BY i.t) p ON p.m = s.y WHERE (o.g IN (SELECT y FROM rgp_b) OR o.id IN (SELECT b FROM rgp_c)) ORDER BY 1, 2, 4; }
step scalar	{ SELECT o.id, (SELECT count(*) FROM (SELECT i.y FROM rgp_b i WHERE i.a = o.g GROUP BY i.y) s) FROM rgp_a o WHERE (o.g IN (SELECT y FROM rgp_b) OR o.id IN (SELECT b FROM rgp_c)) ORDER BY 1; }
step none	{ SELECT o.id, s.* FROM rgp_a o JOIN LATERAL (SELECT i.y, count(*) FROM rgp_b i WHERE i.a = o.id GROUP BY i.y) s ON true WHERE o.id < 0 AND (o.g IN (SELECT y FROM rgp_b) OR o.id IN (SELECT b FROM rgp_c)); }

permutation hashed distinct two scalar none
