# A subquery that failed for one outer row, whose error no row of the joins around it reached, runs again for the next one.
# Expected output from PostgreSQL 19.

setup
{
  CREATE TABLE rfo_o(x int); INSERT INTO rfo_o VALUES (1), (2), (3);
  CREATE TABLE rfo_p(x int, k int); INSERT INTO rfo_p VALUES (2, 1), (3, 1);
  CREATE TABLE rfo_b(k int, v int); INSERT INTO rfo_b VALUES (1, 100), (2, 5);
  ANALYZE rfo_o; ANALYZE rfo_p; ANALYZE rfo_b;
}

teardown
{
  DROP TABLE rfo_o, rfo_p, rfo_b;
}

session s
setup		{ SET enable_nestloop = off; SET enable_mergejoin = off; }
step init	{ SELECT x, (SELECT count(*) FROM rfo_p p JOIN rfo_b b USING (k) WHERE p.x = o.x AND b.v > (SELECT 10 / (o.x - 1))) FROM rfo_o o; }
step hashed	{ SELECT x, (SELECT count(*) FROM rfo_p p JOIN rfo_b b USING (k) WHERE p.x = o.x AND b.v NOT IN (SELECT 10 / (o.x - 1) FROM rfo_b)) FROM rfo_o o; }
step raised	{ SELECT x, (SELECT count(*) FROM rfo_b b WHERE b.v > (SELECT 10 / (o.x - 2))) FROM rfo_o o; }

permutation init hashed raised
