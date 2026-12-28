# The rows of a cross join whose inner table no column is read of, under a subquery that is not pulled up. The expected output is what PostgreSQL 19 printed.

setup
{
  CREATE TABLE cju_t(a numeric, b text); INSERT INTO cju_t SELECT i, 'x' || i FROM generate_series(1, 5) i;
  CREATE TABLE cju_e(a numeric);
}

teardown
{
  DROP TABLE cju_t, cju_e;
}

session s
step counted	{ SELECT w + 1 FROM (SELECT sum(b.p) w FROM cju_t o CROSS JOIN (SELECT max(a) p FROM cju_t) b) s; }
step filtered	{ SELECT w + 1 FROM (SELECT count(b.p) w FROM cju_t o CROSS JOIN (SELECT max(a) p FROM cju_t) b WHERE o.a > 2) s; }
step read	{ SELECT w || '!' FROM (SELECT max(o.b || b.p) w FROM cju_t o CROSS JOIN (SELECT max(a) p FROM cju_t) b) s; }
step empty	{ SELECT w + 1 FROM (SELECT sum(b.p) w FROM cju_e o CROSS JOIN (SELECT max(a) p FROM cju_t) b) s; }

permutation counted filtered read empty
