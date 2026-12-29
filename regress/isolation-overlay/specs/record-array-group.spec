# Grouping by the columns SEARCH and CYCLE add to a recursive query: a record, or an array of records, whose columns both
# terms agree on. The expected output is what PostgreSQL 19 printed.

setup
{
  CREATE TABLE rag_g(f int, t int); INSERT INTO rag_g VALUES (1, 2), (1, 3), (2, 3), (1, 4), (4, 5), (5, 1); ANALYZE rag_g;
}

teardown
{
  DROP TABLE rag_g;
}

session s
step path	{ WITH RECURSIVE s(f, t) AS (SELECT * FROM rag_g WHERE f = 1 UNION ALL SELECT g.* FROM rag_g g, s WHERE g.f = s.t) SEARCH BREADTH FIRST BY f, t SET seq CYCLE f, t SET c USING p SELECT p, count(*) FROM (SELECT f, p FROM s UNION ALL SELECT t, p FROM s) x GROUP BY p ORDER BY p; }
step breadth	{ WITH RECURSIVE s(f, t) AS (SELECT * FROM rag_g WHERE f = 1 UNION ALL SELECT g.* FROM rag_g g, s WHERE g.f = s.t) SEARCH BREADTH FIRST BY f, t SET seq CYCLE f, t SET c USING p SELECT seq, p, count(*) FROM s GROUP BY seq, p ORDER BY 1, 2; }
step depth	{ WITH RECURSIVE s(f, t) AS (SELECT * FROM rag_g WHERE f = 1 UNION ALL SELECT g.* FROM rag_g g, s WHERE g.f = s.t) SEARCH DEPTH FIRST BY f, t SET seq CYCLE f, t SET c USING p SELECT seq, count(*), min(f) FROM s GROUP BY seq ORDER BY 1; }
step distinct	{ WITH RECURSIVE s(f, t) AS (SELECT * FROM rag_g WHERE f = 1 UNION ALL SELECT g.* FROM rag_g g, s WHERE g.f = s.t) SEARCH DEPTH FIRST BY f, t SET seq CYCLE f, t SET c USING p SELECT DISTINCT p FROM s ORDER BY 1; }
step counted	{ WITH RECURSIVE s(f, t) AS (SELECT * FROM rag_g WHERE f = 1 UNION ALL SELECT g.* FROM rag_g g, s WHERE g.f = s.t) SEARCH DEPTH FIRST BY f, t SET seq CYCLE f, t SET c USING p SELECT count(DISTINCT p), count(DISTINCT seq) FROM s; }
step built	{ SELECT ARRAY[ROW(f % 2, 'x'::text)] a, count(*) FROM rag_g GROUP BY 1 ORDER BY 1; }
step sorted	{ SET enable_hashagg = off; }

permutation path breadth depth distinct counted built sorted path breadth depth distinct counted built
