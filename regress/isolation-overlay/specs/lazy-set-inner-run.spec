# A hashed set built at its first probe whose own rows hold a correlated subquery over a sort: the sort runs at each of
# those rows, never once ahead of the first. The expected output is what PostgreSQL 19 printed.

setup
{
  CREATE TABLE lsi_c(id int, g int, t text); INSERT INTO lsi_c SELECT i, i % 4 + 1, 'ab' || i FROM generate_series(1, 9) i;
  CREATE TABLE lsi_s(id int, g int); INSERT INTO lsi_s SELECT i, i FROM generate_series(1, 4) i;
  ANALYZE lsi_c; ANALYZE lsi_s;
}

teardown
{
  DROP TABLE lsi_c, lsi_s;
}

session s
step raise	{ SELECT id FROM lsi_s WHERE id IN (SELECT (SELECT 10 / c.g FROM lsi_s e ORDER BY e.id LIMIT 1) / c.id FROM lsi_c c) ORDER BY 1; }
step text	{ SELECT id FROM lsi_s WHERE id IN (SELECT length((SELECT left(c.t, 2) FROM lsi_s e ORDER BY e.id LIMIT 1)) / c.id FROM lsi_c c) ORDER BY 1; }
step all	{ SELECT id FROM lsi_s WHERE 1 IN (SELECT 1 FROM lsi_c c WHERE c.id / c.id = ALL (SELECT (SELECT length(d.t) FROM lsi_s e ORDER BY e.id LIMIT 1) - 2 FROM lsi_c d)) ORDER BY 1; }

permutation raise text all
