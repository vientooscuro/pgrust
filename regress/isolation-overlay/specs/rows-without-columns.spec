# A FULL JOIN without a join column keeps its other side in a Materialize. Where that side is a join and no column of it is
# read, its rows are of no width: laying them out divided by that width, which stopped the server. Expected output from
# PostgreSQL 19.

setup
{
  CREATE TABLE rwc_a (a int, b int); INSERT INTO rwc_a VALUES (1, 1), (2, 0), (2, 3), (null, null);
  CREATE TABLE rwc_b (a int, b int); INSERT INTO rwc_b VALUES (0, 1), (1, 2), (2, 2), (null, 0), (3, null);
  CREATE TABLE rwc_c (a int, b int); INSERT INTO rwc_c VALUES (2, 1), (null, 2), (1, 3);
  CREATE TABLE rwc_e (a int, b int);
  CREATE TABLE rwc_l (a int, b int); INSERT INTO rwc_l SELECT i % 7, i FROM generate_series(1, 700) i;
  ANALYZE rwc_a; ANALYZE rwc_b; ANALYZE rwc_c; ANALYZE rwc_e; ANALYZE rwc_l;
}

teardown
{
  DROP TABLE rwc_a, rwc_b, rwc_c, rwc_e, rwc_l;
}

session s1
step right { SELECT count(*) FROM rwc_a x FULL JOIN (rwc_c y RIGHT JOIN rwc_b z ON y.b < z.a) ON true; }
step crossed { SELECT count(*), count(x.a) FROM rwc_a x FULL JOIN (rwc_c y CROSS JOIN rwc_b z) ON true; }
step full { SELECT count(*) FROM rwc_a x FULL JOIN (rwc_c y FULL JOIN rwc_b z ON y.b = z.a) ON true; }
step nested { SELECT x.a, count(*) FROM rwc_a x FULL JOIN (rwc_c y JOIN (rwc_b z LEFT JOIN rwc_a w ON z.a = w.b) ON true) ON true GROUP BY 1 ORDER BY 1; }
step empty { SELECT count(*), count(x.a) FROM rwc_a x FULL JOIN (rwc_c y JOIN rwc_e z ON true) ON true; }
step onlyright { SELECT count(*), count(x.a) FROM rwc_e x FULL JOIN (rwc_c y JOIN rwc_b z ON y.a = z.a) ON true; }
step limited { SELECT count(*) FROM (SELECT 1 FROM rwc_a x FULL JOIN (rwc_c y CROSS JOIN rwc_b z) ON true LIMIT 17) q; }
step large { SELECT count(*) FROM rwc_a x FULL JOIN (rwc_l y JOIN rwc_l z ON y.a = z.a) ON true; }
step stored { WITH c AS MATERIALIZED (SELECT FROM rwc_a y JOIN rwc_b z ON true) SELECT (SELECT count(*) FROM c), (SELECT count(*) FROM c x JOIN c y ON true); }
step hashed { SELECT count(*) FROM rwc_a x FULL JOIN (SELECT y.a FROM rwc_c y CROSS JOIN rwc_b z) q ON x.a = q.a; }
step topped { SELECT count(*) FROM (SELECT FROM rwc_a y JOIN rwc_b z ON true ORDER BY y.a, z.b LIMIT 7) q; }
step presorted { SELECT count(*) FROM (SELECT FROM (SELECT a, b FROM rwc_l ORDER BY a OFFSET 0) q ORDER BY a, b LIMIT 90) r FULL JOIN (rwc_c y CROSS JOIN rwc_b z) ON true; }
step appended { SELECT count(*) FROM rwc_a x FULL JOIN (SELECT FROM rwc_c y JOIN rwc_b z ON true UNION ALL SELECT FROM rwc_a) q ON true; }
step setops { SELECT (SELECT count(*) FROM (SELECT FROM rwc_a UNION SELECT FROM rwc_b) q), (SELECT count(*) FROM (SELECT FROM rwc_a INTERSECT ALL SELECT FROM rwc_c) q), (SELECT count(*) FROM (SELECT FROM rwc_b EXCEPT ALL SELECT FROM rwc_c) q); }
step recursive { WITH RECURSIVE r AS (SELECT 1 AS n UNION ALL SELECT n + 1 FROM r WHERE n < 4) SELECT count(*) FROM rwc_a x FULL JOIN (r CROSS JOIN rwc_c y) ON true; }
step grouped { SELECT count(*) FROM rwc_a x FULL JOIN (SELECT FROM rwc_l y JOIN rwc_c z ON y.a = z.a GROUP BY y.a) q ON true; }
step window { SELECT count(*) FROM (SELECT count(*) OVER () FROM rwc_a x FULL JOIN (rwc_c y CROSS JOIN rwc_b z) ON true) q; }
step lateral { SELECT z.a, n FROM rwc_b z CROSS JOIN LATERAL (SELECT count(*) n FROM rwc_a x FULL JOIN (rwc_c y CROSS JOIN rwc_a w) ON true WHERE x.a IS DISTINCT FROM z.a) q ORDER BY 1, 2; }
step rows { SELECT FROM rwc_a x FULL JOIN (rwc_c y CROSS JOIN rwc_e z) ON true; }
step merged { SET enable_hashjoin = off; SET enable_nestloop = off; }
step bare { SET enable_material = off; }
step small { SET work_mem = '64kB'; }

permutation right crossed full nested empty onlyright limited large stored hashed topped presorted appended setops recursive grouped window lateral rows small large crossed stored hashed topped presorted appended setops recursive grouped window lateral rows merged right stored hashed topped presorted appended setops recursive grouped window lateral rows bare right crossed stored hashed topped presorted appended setops recursive grouped window lateral rows
