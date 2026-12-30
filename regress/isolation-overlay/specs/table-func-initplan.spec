# A table function that returns no row never reads the subquery its scan's condition or target list holds, so the subquery's
# error is not raised; with a row it is. Expected output from PostgreSQL 19.

setup
{
  CREATE TABLE tfi_a(id int); INSERT INTO tfi_a SELECT generate_series(1, 20);
}

teardown
{
  DROP TABLE tfi_a;
}

session s
step qual	{ SELECT o FROM json_table('[]', '$[*]' COLUMNS (o FOR ORDINALITY)) j WHERE (SELECT 1 / (id - 1) FROM tfi_a LIMIT 1) > j.o; }
step target	{ SELECT o, (SELECT 1 / (id - 1) FROM tfi_a LIMIT 1) FROM json_table('[]', '$[*]' COLUMNS (o FOR ORDINALITY)) j; }
step row	{ SELECT o FROM json_table('[1]', '$[*]' COLUMNS (o FOR ORDINALITY)) j WHERE (SELECT 1 / (id - 1) FROM tfi_a LIMIT 1) > j.o; }
step fine	{ SELECT o, v, (SELECT max(id) FROM tfi_a) m FROM json_table('[5, 6, 7]', '$[*]' COLUMNS (o FOR ORDINALITY, v int PATH '$')) j WHERE (SELECT min(id) FROM tfi_a) < j.o; }
step arg	{ SELECT o, v FROM json_table((SELECT json_agg(id) FROM tfi_a WHERE id < 5)::jsonb, '$[*]' COLUMNS (o FOR ORDINALITY, v int PATH '$')) j WHERE (SELECT 2) < j.o; }
step nested	{ SELECT a.id, j.v FROM tfi_a a, LATERAL (SELECT v FROM json_table(jsonb_build_array(a.id, a.id + 1), '$[*]' COLUMNS (v int PATH '$')) t WHERE t.v > (SELECT min(id) + 1 FROM tfi_a)) j WHERE a.id < 4 ORDER BY 1, 2; }

permutation qual target row fine arg nested
