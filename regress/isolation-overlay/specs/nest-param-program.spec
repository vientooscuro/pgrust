# Two joins alike but for the outer column the nested loop passes to its inner side: each runs its own program, whichever
# was compiled first. The expected output is what PostgreSQL 19 printed.

setup
{
  CREATE TABLE npp_a(id int, x int); INSERT INTO npp_a SELECT i, i % 4 + 10 FROM generate_series(1, 6) i;
  CREATE TABLE npp_b(id int, a int); INSERT INTO npp_b SELECT i, i FROM generate_series(1, 14) i;
  CREATE INDEX ON npp_b(a); ANALYZE npp_a; ANALYZE npp_b;
}

teardown
{
  DROP TABLE npp_a, npp_b;
}

session s
setup		{ SET enable_hashjoin = off; SET enable_mergejoin = off; SET enable_memoize = off; }
step id	{ SELECT o.id, o.x, i.id FROM npp_a o JOIN npp_b i ON i.a = o.id ORDER BY 1; }
step x	{ SELECT o.id, o.x, i.id FROM npp_a o JOIN npp_b i ON i.a = o.x ORDER BY 1; }
step lid	{ SELECT o.id, o.x, s.k FROM npp_a o JOIN LATERAL (SELECT i.id k FROM npp_b i WHERE i.a = o.id OFFSET 0) s ON true ORDER BY 1; }
step lx	{ SELECT o.id, o.x, s.k FROM npp_a o JOIN LATERAL (SELECT i.id k FROM npp_b i WHERE i.a = o.x OFFSET 0) s ON true ORDER BY 1; }

permutation id x lid lx
