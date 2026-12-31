# A subquery run again per outer row, whose one-time qual reads an InitPlan over a CTE of its own: the InitPlan ran again
# before the CTE did, saw the last outer row's rows, and the qual shut the subquery from the second row on. Expected output
# from PostgreSQL 19.
setup
{
  CREATE TABLE cig_o (k int); INSERT INTO cig_o SELECT generate_series(1, 5); INSERT INTO cig_o VALUES (NULL);
  CREATE TABLE cig_m (k int); INSERT INTO cig_m SELECT generate_series(1, 400); ANALYZE cig_m;
  CREATE TABLE cig_g (v int); INSERT INTO cig_g SELECT generate_series(1, 60);
  CREATE TABLE cig_p (a int) PARTITION BY RANGE (a); CREATE TABLE cig_p1 PARTITION OF cig_p FOR VALUES FROM (0) TO (3);
  CREATE TABLE cig_p2 PARTITION OF cig_p FOR VALUES FROM (3) TO (9); INSERT INTO cig_p SELECT i % 9 FROM generate_series(1, 90) i;
  CREATE SEQUENCE cig_s; ANALYZE cig_o; ANALYZE cig_g; ANALYZE cig_p;
}
teardown { DROP TABLE cig_o, cig_m, cig_g, cig_p; DROP SEQUENCE cig_s; }

session s
step filtered { SELECT o.k, (WITH c AS (SELECT v m FROM cig_g WHERE v = o.k) SELECT 7 FROM c WHERE m = (SELECT max(m) FROM c) AND m = o.k) FROM cig_o o ORDER BY 1; }
step existing { SELECT o.k FROM cig_o o WHERE EXISTS (SELECT 1 FROM (WITH c AS MATERIALIZED (SELECT v m FROM cig_g WHERE v = o.k) SELECT m FROM c WHERE m = (SELECT max(m) FROM c)) q WHERE q.m = o.k) ORDER BY 1; }
step missing { SELECT o.k FROM cig_o o WHERE NOT EXISTS (SELECT 1 FROM (WITH c AS (SELECT v m FROM cig_g WHERE v = o.k) SELECT m FROM c WHERE m = (SELECT max(m) FROM c)) q WHERE q.m = o.k) ORDER BY 1; }
step gated { SELECT o.k, (WITH c AS (SELECT v m FROM cig_g WHERE v <= o.k) SELECT count(*) FROM cig_g g WHERE (SELECT count(*) FROM c) = o.k AND g.v < 3) FROM cig_o o ORDER BY 1; }
step lateral { SELECT o.k, x.* FROM cig_o o LEFT JOIN LATERAL (WITH c AS (SELECT v m FROM cig_g WHERE v <= o.k) SELECT m FROM c WHERE m = (SELECT max(m) FROM c) AND (SELECT sum(m) FROM c) > o.k) x ON true ORDER BY 1, 2; }
step called { SELECT o.k, (WITH c AS MATERIALIZED (SELECT v m, nextval('cig_s') n FROM cig_g WHERE v = o.k) SELECT m FROM c WHERE m = (SELECT max(m) FROM c) AND m = o.k) FROM cig_o o ORDER BY 1; }
step calls { SELECT last_value FROM cig_s; }
step pruned { SELECT o.k, (WITH c AS (SELECT v m FROM cig_g WHERE v = o.k) SELECT count(*) FROM cig_p p WHERE p.a = (SELECT max(m) FROM c)) FROM cig_o o ORDER BY 1; }
step large { SELECT o.k, x.m FROM cig_m o LEFT JOIN LATERAL (WITH c AS (SELECT v m, repeat('x', 2000) || v t FROM cig_g WHERE v <= o.k + 20) SELECT m, t FROM c WHERE t = (SELECT max(t) FROM c) AND (SELECT count(*) FROM c) >= o.k % 25) x ON true WHERE o.k % 7 = 0 OR o.k < 30 ORDER BY 1; }
step larger { SELECT count(*), sum(x.m), sum(length(x.t)) FROM cig_m o LEFT JOIN LATERAL (WITH c AS (SELECT v m, repeat('x', 2000) || v t FROM cig_g WHERE v <= o.k + 20) SELECT m, t FROM c WHERE (SELECT sum(length(t)) FROM c) % 2 = o.k % 2) x ON true; }
step twogates { SELECT o.k, (WITH c AS (SELECT v m FROM cig_g WHERE v <= o.k) SELECT m FROM c WHERE m = o.k AND (SELECT max(m) FROM c) = o.k AND (SELECT count(*) FROM c) = o.k AND (SELECT min(m) FROM c) < 4) FROM cig_o o ORDER BY 1; }
step mixed { SELECT o.k, (WITH c AS (SELECT v m FROM cig_g WHERE v <= o.k) SELECT 10 * m FROM c WHERE m = o.k AND (SELECT count(*) FROM c) % 2 = 1) FROM cig_o o ORDER BY 1; }
step gateonly { SELECT o.k, (WITH c AS (SELECT v m FROM cig_g WHERE v <= o.k) SELECT g.v FROM cig_g g WHERE (SELECT sum(m) FROM c) > 5 AND g.v = o.k) FROM cig_o o ORDER BY 1; }
step bodyonly { SELECT o.k, (WITH c AS (SELECT v m FROM cig_g WHERE v <= o.k) SELECT 1 FROM c WHERE m = o.k AND (SELECT max(v) FROM cig_g WHERE v < o.k) IS NOT NULL) FROM cig_o o ORDER BY 1; }
step nested { SELECT o.k, d.m, (WITH c AS (SELECT v n FROM cig_g WHERE v <= d.m) SELECT n FROM c WHERE n = (SELECT max(n) FROM c) AND n = d.m) FROM cig_o o LEFT JOIN LATERAL (WITH c AS (SELECT v m FROM cig_g WHERE v <= o.k) SELECT m FROM c WHERE (SELECT max(m) FROM c) = o.k) d ON true ORDER BY 1, 2; }
step fetched { BEGIN; DECLARE c CURSOR FOR SELECT o.k, (WITH c AS (SELECT v m FROM cig_g WHERE v = o.k) SELECT 7 FROM c WHERE m = (SELECT max(m) FROM c) AND m = o.k) FROM cig_o o ORDER BY 1; FETCH 1 FROM c; FETCH 2 FROM c; FETCH ALL FROM c; COMMIT; }
step updated { BEGIN; UPDATE cig_o o SET k = k + 100 WHERE EXISTS (WITH c AS (SELECT v m FROM cig_g WHERE v = o.k) SELECT 1 FROM c WHERE m = (SELECT max(m) FROM c) AND m = o.k); SELECT * FROM cig_o ORDER BY 1; ROLLBACK; }
step deleted { BEGIN; DELETE FROM cig_o o WHERE NOT EXISTS (WITH c AS (SELECT v m FROM cig_g WHERE v = o.k) SELECT 1 FROM c WHERE m = (SELECT max(m) FROM c) AND m = o.k); SELECT * FROM cig_o ORDER BY 1; ROLLBACK; }
step small { SET work_mem = '64kB'; }
step nl { SET enable_hashjoin = off; SET enable_material = off; }

permutation filtered existing missing gated lateral called calls pruned large larger twogates mixed gateonly bodyonly nested fetched updated deleted nl filtered existing missing gated lateral called calls pruned large larger twogates mixed gateonly bodyonly nested fetched updated deleted small large larger twogates mixed gateonly bodyonly nested fetched
