# A query PostgreSQL 19's planner fails on is an error of its statement here too, and the server lives on: a pushed-down
# condition over a subquery whose dropped output is an aggregate over a sublink. Expected output from PostgreSQL 19.

setup
{
  CREATE TABLE pmr_a(id int PRIMARY KEY); CREATE TABLE pmr_b(id int, g int); INSERT INTO pmr_a VALUES (1); INSERT INTO pmr_b VALUES (1, 1);
}

teardown
{
  DROP TABLE pmr_a, pmr_b;
}

session s
step fail	{ WITH w AS (SELECT min(a.id) c0, bool_and(EXISTS (SELECT 1 FROM pmr_b b WHERE b.g NOT IN (SELECT 1 FROM pmr_b d WHERE d.id = d.g))) c3 FROM pmr_a a) SELECT c0 FROM w WHERE c0 >= ANY (ARRAY[1, 2] || (c0 % 50)); }
step live	{ SELECT count(*) FROM pmr_a; }

permutation fail live
