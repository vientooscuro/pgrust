# Grouping sets over aggregates whose argument is a correlated subquery: each row's own answer goes into each set's group.
# The expected output is what PostgreSQL 19 printed.

setup
{
  CREATE TABLE gas_x(id int, g int, t text); INSERT INTO gas_x SELECT i, i % 3, 'x' || i FROM generate_series(1, 7) i;
  CREATE TABLE gas_s(id int); INSERT INTO gas_s SELECT i FROM generate_series(1, 5) i;
  ANALYZE gas_x; ANALYZE gas_s;
}

teardown
{
  DROP TABLE gas_x, gas_s;
}

session s
step one	{ SELECT x.id, array_agg((SELECT count(*) FROM gas_s s WHERE s.id <= x.id)) FROM gas_x x WHERE id < 4 GROUP BY ROLLUP (x.id) ORDER BY 1; }
step many	{ SELECT x.g, string_agg((SELECT sum(s.id) FROM gas_s s WHERE s.id <= x.id)::text, ',' ORDER BY x.id) FROM gas_x x GROUP BY ROLLUP (x.g) ORDER BY 1; }
step sets	{ SELECT x.g, x.id, max((SELECT max(s.id)::text FROM gas_s s WHERE s.id <= x.id)), sum((SELECT count(*) FROM gas_s s WHERE s.id <= x.id)) FROM gas_x x GROUP BY GROUPING SETS ((x.g), (x.id), ()) ORDER BY 1, 2; }
step pct	{ SELECT x.g, percentile_disc(0) WITHIN GROUP (ORDER BY (SELECT sum(s.id) FROM gas_s s WHERE s.id < x.id)) FROM gas_x x GROUP BY ROLLUP (x.g) ORDER BY 1; }
step sorted	{ SET enable_hashagg = off; SELECT x.g, string_agg((SELECT x.t || count(*) FROM gas_s s WHERE s.id <= x.id), ',' ORDER BY x.id) FROM gas_x x GROUP BY ROLLUP (x.g) ORDER BY 1; }

permutation one many sets pct sorted
