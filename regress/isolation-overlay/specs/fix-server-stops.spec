# Statements that ended the server: PostgreSQL 19.0 falls over most of them too, so the output is that of its later
# fixes (036473a, fba1717, 206714d, e755aff behind 18.7). Two more answers follow REL_19_STABLE rather than 19.0: the clamped
# positions of a phrase search, and no shell type for a C function that returns SETOF an unknown type.

setup
{
 CREATE TABLE rf (id int, f2 int); INSERT INTO rf VALUES (1, 11), (2, 22);
}

teardown
{
 DROP TABLE rf;
}

session s1
step rollup	{ SELECT array[]::varchar(500)[] GROUP BY ROLLUP (cast('true' AS boolean)); SELECT 1+2 AS three, (1+2)*10 AS x WHERE false GROUP BY ROLLUP (three); }
step rollup_copy	{ SELECT (1+2)*10 AS a, (1+2)*10 AS b, count(*) FROM rf WHERE id > f2 GROUP BY ROLLUP (1); SELECT (1+2)*10 AS a, (1+2)*10 AS b, count(*) FROM rf GROUP BY ROLLUP (1) ORDER BY 1; SELECT 5 AS a, id, 5 AS b, count(*) FROM rf GROUP BY CUBE (1, 2) ORDER BY 1, 2, 3; SELECT 5 AS a, count(*) FROM rf WHERE id > f2 GROUP BY ROLLUP (1) HAVING 5 = 5; SELECT now() = now() AS a, now() = now() AS b, count(*) FROM rf GROUP BY ROLLUP (1) ORDER BY 1; }
step rollup_join	{ SELECT 'x'::text AS a, 'x'::text || 'y' AS b, count(*) FROM rf r JOIN rf s USING (id) GROUP BY ROLLUP (1) ORDER BY 1; SELECT 'x'::text AS a, 'x'::text || 'y' AS b, count(*) FROM rf r JOIN rf s USING (id) WHERE r.f2 < 0 GROUP BY ROLLUP (1); }
step sets_states	{ SELECT r.id, array_agg(r.f2 ORDER BY r.f2) FROM rf r WHERE r.id <> (SELECT count(*) FROM rf s WHERE r.id <> s.id) + 5 GROUP BY GROUPING SETS ((r.id), (r.f2)) ORDER BY 1, 2; SELECT string_agg(DISTINCT r.f2::text, ',') FROM rf r WHERE r.id <> (SELECT count(*) FROM rf s WHERE r.id <> s.id) + 5 GROUP BY ROLLUP (r.id) ORDER BY 1; }
step equal_items	{ SET pgrust.gravity_groupingsets_rewrite = force; SELECT * FROM (SELECT id AS x, id AS y, count(*) FROM rf GROUP BY GROUPING SETS ((1), (2))) s ORDER BY 1, 2; SELECT * FROM (SELECT id AS x, id AS y, f2, count(*) FROM rf GROUP BY GROUPING SETS ((1), (2), (1, 3), (2, 3), ())) s ORDER BY 1, 2, 3; SELECT * FROM (SELECT 7 AS x, 7 AS y, count(*) FROM rf GROUP BY CUBE (1, 2)) s ORDER BY 1, 2; SELECT count(*) FROM (SELECT DISTINCT id AS x, id AS y FROM rf GROUP BY GROUPING SETS ((1), (2))) s; SELECT id AS x, id AS y FROM rf GROUP BY GROUPING SETS ((1), (2)) ORDER BY 2 LIMIT 2; RESET pgrust.gravity_groupingsets_rewrite; }
step full_rescan	{ SELECT o.id, s.* FROM rf o, LATERAL (SELECT o.id AS k, count(*), count(a.id) AS l, count(b.id) AS r FROM rf a FULL JOIN rf b ON a.id = b.f2 - 10 GROUP BY 1) s ORDER BY 1; SELECT o.id, (SELECT count(*) FROM rf a RIGHT JOIN rf b ON a.id = b.f2 - 10 HAVING count(*) > o.id) FROM rf o ORDER BY 1; }
step union_rescan	{ SELECT o.id, (SELECT count(*) FROM (SELECT id FROM rf UNION ALL SELECT f2 FROM rf) a FULL JOIN rf b ON a.id = b.f2 - 10 HAVING count(*) > o.id) FROM rf o ORDER BY 1; }
step outer_var	{ SELECT s.* FROM (VALUES (1), (2)) AS o (a), LATERAL (SELECT o.a, coalesce(o.a, -1) AS b FROM rf GROUP BY ROLLUP (o.a)) s ORDER BY s.a, s.b; }
step search	{ WITH RECURSIVE t(x) AS (SELECT 1 UNION ALL SELECT max(x) OVER (ORDER BY x) + 1 FROM t WHERE x < 3) SEARCH DEPTH FIRST BY x SET o SELECT * FROM t; WITH RECURSIVE t(x) AS (SELECT 1 UNION ALL SELECT DISTINCT x FROM t) CYCLE x SET m USING p SELECT * FROM t; }
step whole_row	{ CREATE FUNCTION rfw(int) RETURNS SETOF rf LANGUAGE sql AS 'SELECT s FROM (SELECT * FROM rf) s'; }
step alive	{ SELECT count(*) FROM rf; }

permutation rollup rollup_copy rollup_join sets_states equal_items full_rescan union_rescan outer_var search whole_row alive
