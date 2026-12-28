# Rows and refusals of the executor: a bitmap key evaluated at run time on a nested loop's inner side is evaluated at every open
# (it was read as 0 and every row of the table came back), an explained ordered walk with such a key no longer stops the server, more than eight sorted group keys under a longer Sort and a window
# row its run condition drops beside a projection that may raise.

setup
{
 CREATE TABLE ko (id int, v text); INSERT INTO ko SELECT g, 'm' || g FROM generate_series(1, 50) g;
 CREATE TABLE ki (id int, h timestamptz, x int); INSERT INTO ki SELECT 1 + g % 50, '2026-01-01 00:00+00'::timestamptz + g * interval '1 hour', g FROM generate_series(1, 20000) g; CREATE INDEX ki_h ON ki (h); CREATE INDEX ki_x ON ki (x);
 CREATE TABLE kr AS SELECT '2026-01-01 00:00+00'::timestamptz + g * interval '1 hour' h, g x FROM generate_series(1, 200000) g; CREATE INDEX kr_h ON kr (h);
 CREATE TABLE k9 AS SELECT g%2 a, g%3 b, g%2 c, g%3 d, g%2 e, g%3 f, g%2 g, g%3 h, g%2 i, g%5 x FROM generate_series(1, 300) g;
 CREATE TABLE kw AS SELECT g a, 1 + g%3 b, chr(112 + g%3) c FROM generate_series(1, 30) g;
}
setup
{
 VACUUM ANALYZE ko;
}
setup
{
 VACUUM ANALYZE ki;
}
setup
{
 VACUUM ANALYZE kr;
}
setup
{
 VACUUM ANALYZE k9;
}
setup
{
 VACUUM ANALYZE kw;
}

teardown
{
 DROP TABLE ko, ki, kr, k9, kw;
}

session s1
step nested	{ SET enable_hashjoin = off; SET enable_mergejoin = off; SET enable_material = off; SET enable_memoize = off; SET enable_seqscan = off; SET enable_indexscan = off; SET enable_indexonlyscan = off; SET plan_cache_mode = force_generic_plan; }
step join	{ SELECT count(*), min(x) FROM (SELECT x FROM ko o JOIN ki i ON i.id = o.id WHERE o.v LIKE '%m7' AND i.h >= date_trunc('hour', '2028-01-01 00:00+00'::timestamptz) LIMIT 100000) s; }
step either	{ SELECT count(*), min(x) FROM (SELECT x FROM ko o JOIN ki i ON i.id = o.id WHERE o.v LIKE '%m7' AND (i.h >= date_trunc('hour', '2028-01-01 00:00+00'::timestamptz) OR i.x = 6) LIMIT 100000) s; }
step left	{ SELECT count(*), count(x) FROM (SELECT x FROM ko o LEFT JOIN ki i ON i.id = o.id AND i.h >= date_trunc('hour', '2028-01-01 00:00+00'::timestamptz) LIMIT 100000) s; }
step lateral	{ SELECT o.id, l.n FROM ko o CROSS JOIN LATERAL (SELECT count(*) n FROM ki i WHERE i.id = o.id AND i.h >= date_trunc('hour', '2028-01-01 00:00+00'::timestamptz)) l WHERE o.v LIKE '%m7'; }
step param	{ PREPARE k (timestamptz) AS SELECT count(*) FROM (SELECT x FROM ko o JOIN ki i ON i.id = o.id WHERE o.v LIKE '%m7' AND i.h >= $1 - interval '1 hour' LIMIT 100000) s; EXECUTE k ('2028-01-01 01:00+00'); EXECUTE k ('2028-04-01 01:00+00'); EXECUTE k (NULL); }
step plain	{ RESET ALL; }
step ordered	{ SELECT count(*), sum(x) FROM (SELECT h, x FROM kr WHERE h >= date_trunc('hour', '2028-01-01 00:00+00'::timestamptz) ORDER BY h OFFSET 0) s; DO $$ BEGIN EXECUTE 'EXPLAIN (ANALYZE, COSTS OFF) SELECT h, x FROM kr WHERE h >= date_trunc(''hour'', ''2028-01-01 00:00+00''::timestamptz) ORDER BY h'; END $$; SELECT 'alive' AS server; }
step nine_keys	{ SET enable_hashagg = off; SELECT a, b, c, d, e, f, g, h, i, count(DISTINCT x), string_agg(DISTINCT x::text, ',') FROM k9 GROUP BY 1, 2, 3, 4, 5, 6, 7, 8, 9 ORDER BY 1, 2; RESET enable_hashagg; }
step dropped	{ SELECT * FROM (SELECT b, a / b AS x, c = 'q' AS y, row_number() OVER (PARTITION BY b ORDER BY a) AS n FROM kw) z WHERE n <= 1 ORDER BY b; }

permutation nested join either left lateral param plain ordered nine_keys dropped
