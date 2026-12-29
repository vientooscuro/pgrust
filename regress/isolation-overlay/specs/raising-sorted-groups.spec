# Aggregates with an ORDER BY that may fail, in grouping sets and beside other work that may fail.
# Expected output from PostgreSQL 19.

setup
{
  CREATE TABLE rsg_a(id int, g int, t text); INSERT INTO rsg_a SELECT i, i % 5, 'v' || i FROM generate_series(1, 12) i; ANALYZE rsg_a;
}

teardown
{
  DROP TABLE rsg_a;
}

session s
step sets	{ SELECT g, jsonb_agg(t ORDER BY id) FROM rsg_a GROUP BY GROUPING SETS ((g), ()) ORDER BY g; }
step roll	{ SELECT g, id % 2 z, json_agg(t ORDER BY id), grouping(g, id % 2) FROM rsg_a GROUP BY ROLLUP (g, id % 2) ORDER BY 1, 2, 4; }
step keyed	{ SELECT -g k, jsonb_agg(10 / id ORDER BY id), min(100 / id), sum(DISTINCT id::numeric) FROM rsg_a GROUP BY -g ORDER BY 1; }
step expr	{ SELECT -a.g k, jsonb_agg(a.t ORDER BY a.id, b.id), bool_and(nullif(a.g, a.id) IS NULL) FROM rsg_a a JOIN rsg_a b ON a.id / 1 = b.id GROUP BY -a.g ORDER BY 1; }
step fails	{ SELECT g, jsonb_object_agg(nullif(t, 'v3'), id ORDER BY id) FROM rsg_a GROUP BY ROLLUP (g) ORDER BY 1; }
step first	{ SELECT g, jsonb_agg(t ORDER BY id) FROM rsg_a GROUP BY ROLLUP (g) ORDER BY g LIMIT 1; }

permutation sets roll keyed expr fails first
