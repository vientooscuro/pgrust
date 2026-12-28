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
step outer_var	{ SELECT s.* FROM (VALUES (1), (2)) AS o (a), LATERAL (SELECT o.a, coalesce(o.a, -1) AS b FROM rf GROUP BY ROLLUP (o.a)) s ORDER BY s.a, s.b; }
step search	{ WITH RECURSIVE t(x) AS (SELECT 1 UNION ALL SELECT max(x) OVER (ORDER BY x) + 1 FROM t WHERE x < 3) SEARCH DEPTH FIRST BY x SET o SELECT * FROM t; WITH RECURSIVE t(x) AS (SELECT 1 UNION ALL SELECT DISTINCT x FROM t) CYCLE x SET m USING p SELECT * FROM t; }
step whole_row	{ CREATE FUNCTION rfw(int) RETURNS SETOF rf LANGUAGE sql AS 'SELECT s FROM (SELECT * FROM rf) s'; }
step alive	{ SELECT count(*) FROM rf; }

permutation rollup rollup_copy rollup_join outer_var search whole_row alive
