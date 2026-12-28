# pg_column_size() of a stored column read past joins and sorts: the size the table stores.
# The expected output is what PostgreSQL 19 printed.

setup
{
  CREATE TABLE ssj_t(id int, k int, j jsonb, t text, n numeric, l text);
  INSERT INTO ssj_t SELECT i, i % 3, jsonb_build_object('x', i), repeat('a', i * 60), i * 1.25, CASE WHEN i % 2 = 0 THEN 'short' END FROM generate_series(1, 6) i;
  CREATE TABLE ssj_m(k int); INSERT INTO ssj_m VALUES (0), (1), (1);
  ANALYZE ssj_t; ANALYZE ssj_m;
}

teardown
{
  DROP TABLE ssj_t, ssj_m;
}

session s
step semi	{ SELECT id, pg_column_size(j), pg_column_size(t), pg_column_size(n), pg_column_size(l) FROM ssj_t WHERE k IN (SELECT k FROM ssj_m) ORDER BY id; }
step joined	{ SELECT t.id, pg_column_size(t.j), pg_column_size(t.t), pg_column_size(t.n), pg_column_size(t.l) FROM ssj_m m LEFT JOIN ssj_t t ON t.k = m.k ORDER BY 1; }
step sorted	{ SELECT id, pg_column_size(j), pg_column_size(t) FROM (SELECT * FROM ssj_t ORDER BY id DESC LIMIT 3) s; }

permutation semi joined sorted
