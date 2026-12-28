# A set-returning function as a merge join's outer: the inner rows past its last row are filled at its end; one constant row
# as a set operation's left side: its group is handed on there. The expected
# output is what PostgreSQL 19 printed.

setup
{
  CREATE TABLE smt_t(x int); INSERT INTO smt_t VALUES (7), (1), (9), (6); ANALYZE smt_t;
}

teardown
{
  DROP TABLE smt_t;
}

session s
setup		{ SET enable_hashjoin = off; }
step full	{ SELECT o, x FROM generate_series(5, 7) WITH ORDINALITY f(v, o) FULL JOIN smt_t ON o = x ORDER BY 1, 2; }
step empty	{ SELECT o, x FROM unnest(ARRAY[]::text[]) WITH ORDINALITY f(v, o) FULL JOIN smt_t ON o = x ORDER BY 1, 2; }
step chain	{ SELECT f.o, x, g.o FROM generate_series(5, 7) WITH ORDINALITY f(v, o) FULL JOIN smt_t ON f.o = x FULL JOIN generate_series(1, 2) WITH ORDINALITY g(v, o) ON x = g.o ORDER BY 1, 2, 3; }
step sum	{ SELECT count(*), sum(x) FROM generate_series(5, 7) WITH ORDINALITY f(v, o) FULL JOIN smt_t ON o = x; }
step group	{ SELECT o, count(x) FROM generate_series(5, 7) WITH ORDINALITY f(v, o) FULL JOIN smt_t ON o = x GROUP BY o ORDER BY 1; }
step except	{ SELECT 1 EXCEPT SELECT 2 FROM smt_t; }
step intersect	{ SELECT 'a' INTERSECT ALL SELECT 'a' FROM smt_t; }

permutation full empty chain sum group except intersect
