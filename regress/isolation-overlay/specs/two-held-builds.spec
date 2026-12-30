# Two hash joins whose builds both fail: the error is that of the build the first row reaches first, the inner join's. Expected
# output from PostgreSQL 19.

setup
{
  CREATE TABLE thb_a(id int, g int); INSERT INTO thb_a SELECT i, i % 9 FROM generate_series(1, 3000) i;
  CREATE TABLE thb_b(id int); INSERT INTO thb_b SELECT generate_series(1, 20);
  CREATE TABLE thb_c(id int); INSERT INTO thb_c SELECT generate_series(1, 20); ANALYZE thb_a, thb_b, thb_c;
}

teardown
{
  DROP TABLE thb_a, thb_b, thb_c;
}

session s
setup		{ SET enable_nestloop = off; SET enable_mergejoin = off; SET max_parallel_workers_per_gather = 0; }
step both	{ SELECT sum(b.v), sum(c.v) FROM thb_a a JOIN (SELECT id, 1 / (id - 7) v FROM thb_b OFFSET 0) b ON a.id = b.id JOIN (SELECT id, ln((id - 9)::numeric) v FROM thb_c OFFSET 0) c ON a.g = c.id; }
step swapped	{ SELECT sum(b.v), sum(c.v) FROM thb_a a JOIN (SELECT id, ln((id - 9)::numeric) v FROM thb_b OFFSET 0) b ON a.id = b.id JOIN (SELECT id, 1 / (id - 7) v FROM thb_c OFFSET 0) c ON a.g = c.id; }
step lefts	{ SELECT sum(b.v), sum(c.v) FROM thb_a a LEFT JOIN (SELECT id, 1 / (id - 7) v FROM thb_b OFFSET 0) b ON a.id = b.id LEFT JOIN (SELECT id, ln((id - 9)::numeric) v FROM thb_c OFFSET 0) c ON a.g = c.id; }
step second	{ SELECT sum(b.v), sum(c.v) FROM thb_a a JOIN (SELECT id, 1 / (id - 77) v FROM thb_b OFFSET 0) b ON a.id = b.id JOIN (SELECT id, ln((id - 9)::numeric) v FROM thb_c OFFSET 0) c ON a.g = c.id; }
step none	{ SELECT sum(b.v), sum(c.v) FROM (SELECT * FROM thb_a WHERE id < 0) a JOIN (SELECT id, 1 / (id - 7) v FROM thb_b OFFSET 0) b ON a.id = b.id JOIN (SELECT id, ln((id - 9)::numeric) v FROM thb_c OFFSET 0) c ON a.g = c.id; }
step agg	{ SELECT count(*) FROM (SELECT a.g, max(b.v) m FROM thb_a a JOIN (SELECT id, 1 / (id - 7) v FROM thb_b OFFSET 0) b ON a.id = b.id GROUP BY a.g) x JOIN (SELECT id, ln((id - 9)::numeric) v FROM thb_c OFFSET 0) c ON x.g = c.id WHERE c.v > 0; }

permutation both swapped lefts second none agg
