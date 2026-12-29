# The whole row of a subquery or JSON_TABLE under a WHERE clause that is constantly false.
# Expected output from PostgreSQL 19.

setup
{
  CREATE TABLE drr_a(id int, g int, t text); INSERT INTO drr_a SELECT i, i % 5, 'v' || i FROM generate_series(1, 12) i; ANALYZE drr_a;
}

teardown
{
  DROP TABLE drr_a;
}

session s
step json	{ SELECT v::text, v.o FROM json_table('[1,2]'::jsonb, '$[*]' COLUMNS (o FOR ORDINALITY)) v WHERE 1 = 2; }
step sub	{ SELECT v::text FROM (SELECT id, g FROM drr_a OFFSET 0) v WHERE 1 = 2; }
step agg	{ SELECT max(v::text), count(*) FROM (SELECT id, g FROM drr_a OFFSET 0) v WHERE NULL; }
step join	{ SELECT v::text, a.id FROM json_table('[1,2]'::jsonb, '$[*]' COLUMNS (o FOR ORDINALITY)) v JOIN drr_a a ON true WHERE false; }
step left	{ SELECT a.id, w.x FROM drr_a a LEFT JOIN (SELECT v::text x FROM (SELECT id, g FROM drr_a OFFSET 0) v WHERE 1 = 2) w ON true WHERE a.id < 3 ORDER BY 1; }
step row	{ SELECT v FROM (SELECT id, g FROM drr_a OFFSET 0) v WHERE 1 = 2; }
step some	{ SELECT v::text FROM (SELECT id, g FROM drr_a ORDER BY id OFFSET 0) v WHERE id < 3; }

permutation json sub agg join left row some
