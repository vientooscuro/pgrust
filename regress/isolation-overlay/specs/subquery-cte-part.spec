# A CTE run once and read part by part from a subquery run again per outer row: what its plan built (a hash aggregate, the
# arrays it prints) and the call it stopped in stay while the subquery's own memory is freed at each run. Read over memory
# handed out again, the statement failed, gave other rows or stopped the server. Expected output from PostgreSQL 19.

setup { CREATE TABLE scp_one (x int); }
teardown { DROP TABLE scp_one; }

session s1
step grouped { WITH c AS MATERIALIZED (SELECT 'k' || i AS a, count(*) AS b FROM generate_series(1, 20000) i GROUP BY 1) SELECT o.v, (SELECT sum(n) FROM (SELECT l.a, count(*) AS n FROM (SELECT * FROM c LIMIT o.v * 3000) l GROUP BY 1) g) FROM generate_series(1, 6) o(v); }
step small { WITH c AS MATERIALIZED (SELECT 'k' || i AS a, count(*) AS b FROM generate_series(1, 5000) i GROUP BY 1) SELECT o.v, (SELECT count(*) FILTER (WHERE a !~ '^k[0-9]+$') || '/' || sum(n) FROM (SELECT l.a, sum(b) AS n FROM (SELECT * FROM c LIMIT o.v * 900) l GROUP BY 1) g) FROM generate_series(1, 6) o(v); }
step arrays { SET enable_hashagg = off; WITH c AS MATERIALIZED (SELECT 'k' || i AS a, sum(b) AS b FROM (SELECT i, array_agg('k' || i) z, count(*) b FROM generate_series(1, 9000) i GROUP BY i) q(i, z, b) GROUP BY i) SELECT o.v, (SELECT sum(n) FROM (SELECT l.a, sum(b) AS n FROM (SELECT * FROM c LIMIT o.v * 1500) l GROUP BY ROLLUP (1)) g WHERE a IS NULL) FROM generate_series(1, 8) o(v); RESET enable_hashagg; }
step readers { WITH c AS MATERIALIZED (SELECT DISTINCT 'k' || i AS a FROM generate_series(1, 7000) i) SELECT (SELECT count(*) FROM (SELECT a FROM c LIMIT 1000) x WHERE a ~ '^k[0-9]+$'), (SELECT count(DISTINCT a) FROM (SELECT a FROM c LIMIT 6000) x WHERE a ~ '^k[0-9]+$'), (SELECT count(DISTINCT a) FROM c WHERE a ~ '^k[0-9]+$'); }
step recursive { WITH RECURSIVE r(n, t) AS (SELECT 1, 'k1' UNION ALL SELECT n + 1, 'k' || (n + 1) FROM r WHERE n < 3000 AND 'k' || n NOT IN (SELECT 'q' || j FROM generate_series(1, 500) j)) SELECT o.v, (SELECT sum(k) FROM (SELECT t, count(*) k FROM (SELECT * FROM r LIMIT o.v * 600) q GROUP BY 1) z) FROM generate_series(1, 7) o(v); }
step stop { WITH RECURSIVE r(n, t) AS (SELECT 1, 'k1' UNION SELECT n + 1, 'k' || (n + 1) FROM r WHERE n < 30 AND n NOT IN (SELECT -j FROM generate_series(1, 5000) j)) SELECT o.v, (SELECT sum(n) FROM (SELECT n FROM r LIMIT o.v * 6) q) FROM generate_series(1, 7) o(v); }
step lateral { WITH c AS MATERIALIZED (SELECT x.i, g.k FROM generate_series(1, 3000) x(i) CROSS JOIN LATERAL (SELECT 'k' || (j + x.i) k, count(*) FROM generate_series(1, 50) j GROUP BY 1) g) SELECT o.v, (SELECT count(*) || '/' || count(*) FILTER (WHERE k !~ '^k[0-9]+$') FROM (SELECT * FROM c LIMIT o.v * 4500) l), (SELECT count(*) FROM (SELECT k FROM c OFFSET o.v * 1000 LIMIT 7000) l WHERE k IS NOT NULL) FROM generate_series(1, 6) o(v); }
step term { WITH RECURSIVE r(n, t) AS (SELECT 1, 'k1' UNION ALL (WITH w AS MATERIALIZED (SELECT r.n, s.t FROM r JOIN (SELECT 'k' || j AS t, count(*) FROM generate_series(1, 3000) j GROUP BY 1) s ON s.t = 'k' || r.n) SELECT w.n + 1, w.t FROM w WHERE w.n < 40)) SELECT count(*), sum(n), min(t), max(t), count(*) FILTER (WHERE t !~ '^k[0-9]+$') FROM r; }

permutation grouped small arrays readers recursive stop lateral term
