# pg_column_size where no tuple copy packs the value: a type whose storage is PLAIN, a value made in the expression, a
# hashed group's input, a scan that hands on the stored tuple. The expected output is what PostgreSQL 19 printed.

setup
{
  CREATE TABLE ssu_t(a int, q tsquery);
  INSERT INTO ssu_t SELECT g, ('w' || g)::tsquery FROM generate_series(1, 9) g;
  ALTER TABLE ssu_t ADD COLUMN c text DEFAULT 'abc';
  CREATE TABLE ssu_x(t text);
  INSERT INTO ssu_x SELECT 'v' || g FROM generate_series(1, 50) g;
  ANALYZE ssu_t; ANALYZE ssu_x;
}

teardown
{
  DROP TABLE ssu_t, ssu_x;
}

session s
step vector	{ SELECT sum(pg_column_size(indkey)) > 0 AS any FROM pg_index; }
step tsquery	{ SELECT sum(pg_column_size(q)) FROM ssu_t; }
step made	{ SELECT sum(pg_column_size(t) + pg_column_size(upper(t))) FROM ssu_x; }
step hashed	{ SELECT length(t) AS g, sum(pg_column_size(t)) FROM ssu_x GROUP BY 1 ORDER BY 1; }
step handed	{ SELECT sum(pg_column_size(coalesce(t, ''))) FROM ssu_x; }

permutation vector tsquery made hashed handed
