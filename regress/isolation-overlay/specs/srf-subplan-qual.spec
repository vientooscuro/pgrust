# A set-returning function called with the outer row's column, its rows filtered by a subquery test: the test's own
# parameters are not the function's. Expected output from PostgreSQL 19.

setup
{
  CREATE TABLE ssq_o(id int, ta text[]); CREATE TABLE ssq_i(id int, t text);
  INSERT INTO ssq_o VALUES (1, ARRAY['a', 'b']), (2, ARRAY['b', NULL]), (3, NULL), (4, ARRAY['c', 'x', 'x']);
  INSERT INTO ssq_i VALUES (1, 'a'), (2, 'a'), (4, 'x');
  ANALYZE ssq_o; ANALYZE ssq_i;
}

teardown
{
  DROP TABLE ssq_o, ssq_i;
}

session s
step corr	{ SELECT o.id, f.v FROM ssq_o o, unnest(o.ta) f(v) WHERE f.v NOT IN (SELECT i.t FROM ssq_i i WHERE i.id = o.id) ORDER BY 1, 2; }
step self	{ SELECT o.id, f.v FROM ssq_o o, unnest(o.ta) f(v) WHERE f.v IN (SELECT f.v FROM ssq_i i WHERE i.id = o.id) ORDER BY 1, 2; }
step null	{ SELECT count(*) FROM ssq_o o, unnest(o.ta) f(v) WHERE (f.v, o.id) NOT IN (SELECT o.ta[1], 1 WHERE NULL); }

permutation corr self null
