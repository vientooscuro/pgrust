# A LIMIT over sorted groups orders pointers to the groups in its own call's memory. A sort kept that memory for its reader,
# a LIMIT did not: a lazily filled Material, an InitPlan or the reader's own table took it, and the reader found no rows or
# stopped the server. Expected output from PostgreSQL 19.
setup
{
  CREATE TABLE tla_o (k int); INSERT INTO tla_o SELECT generate_series(1, 5);
  CREATE TABLE tla_b (w int); INSERT INTO tla_b SELECT generate_series(0, 2060);
  CREATE TABLE tla_e (v int, t text); INSERT INTO tla_e SELECT i, repeat('x', 300) FROM generate_series(1, 40) i; DELETE FROM tla_e;
  ANALYZE tla_o; ANALYZE tla_b;
}
teardown { DROP TABLE tla_o, tla_b, tla_e; }

session s
step sortedright { SELECT k FROM tla_o WHERE k IN (SELECT q.m FROM (SELECT w % 5 m, count(*) FROM tla_b GROUP BY 1 ORDER BY 2, 1 LIMIT 3) q LEFT JOIN (SELECT w % 5 m, count(*) FROM tla_b GROUP BY 1 ORDER BY 2, 1 OFFSET 0) z ON true); }
step csortedright { BEGIN; DECLARE c CURSOR FOR SELECT k FROM tla_o WHERE k IN (SELECT q.m FROM (SELECT w % 5 m, count(*) FROM tla_b GROUP BY 1 ORDER BY 2, 1 LIMIT 3) q LEFT JOIN (SELECT w % 5 m, count(*) FROM tla_b GROUP BY 1 ORDER BY 2, 1 OFFSET 0) z ON true); FETCH 1 FROM c; FETCH ALL FROM c; COMMIT; }
step topright { SELECT k FROM tla_o WHERE k IN (SELECT q.m FROM (SELECT w % 5 m, count(*) FROM tla_b GROUP BY 1 ORDER BY 2, 1 LIMIT 3) q LEFT JOIN (SELECT w % 7 m, count(*) FROM tla_b GROUP BY 1 ORDER BY 2 DESC, 1 LIMIT 4) z ON true); }
step ctopright { BEGIN; DECLARE c CURSOR FOR SELECT k FROM tla_o WHERE k IN (SELECT q.m FROM (SELECT w % 5 m, count(*) FROM tla_b GROUP BY 1 ORDER BY 2, 1 LIMIT 3) q LEFT JOIN (SELECT w % 7 m, count(*) FROM tla_b GROUP BY 1 ORDER BY 2 DESC, 1 LIMIT 4) z ON true); FETCH 1 FROM c; FETCH ALL FROM c; COMMIT; }
step existing { SELECT k FROM tla_o WHERE EXISTS (SELECT 1 FROM (SELECT w % 5 m, count(*) FROM tla_b GROUP BY 1 ORDER BY 2, 1 LIMIT 3) q LEFT JOIN (SELECT w % 7 m, count(*) FROM tla_b GROUP BY 1 ORDER BY 2 DESC, 1 LIMIT 4) z ON true WHERE q.m = k); }
step cexisting { BEGIN; DECLARE c CURSOR FOR SELECT k FROM tla_o WHERE EXISTS (SELECT 1 FROM (SELECT w % 5 m, count(*) FROM tla_b GROUP BY 1 ORDER BY 2, 1 LIMIT 3) q LEFT JOIN (SELECT w % 7 m, count(*) FROM tla_b GROUP BY 1 ORDER BY 2 DESC, 1 LIMIT 4) z ON true WHERE q.m = k); FETCH 1 FROM c; FETCH ALL FROM c; COMMIT; }
step grouped { SELECT q.m, count(*) FROM (SELECT w % 5 m, count(*) FROM tla_b GROUP BY 1 ORDER BY 2, 1 LIMIT 3) q LEFT JOIN (SELECT w % 5 m, count(*) FROM tla_b GROUP BY 1 ORDER BY 2, 1 OFFSET 0) z ON z.m < q.m GROUP BY 1 ORDER BY 1; }
step cgrouped { BEGIN; DECLARE c CURSOR FOR SELECT q.m, count(*) FROM (SELECT w % 5 m, count(*) FROM tla_b GROUP BY 1 ORDER BY 2, 1 LIMIT 3) q LEFT JOIN (SELECT w % 5 m, count(*) FROM tla_b GROUP BY 1 ORDER BY 2, 1 OFFSET 0) z ON z.m < q.m GROUP BY 1 ORDER BY 1; FETCH 1 FROM c; FETCH ALL FROM c; COMMIT; }
step initplan { SELECT q.m, q.count FROM (SELECT w % 5 m, count(*) FROM tla_b GROUP BY 1 ORDER BY 2, 1 LIMIT 3) q WHERE q.m < (SELECT max(z.m) FROM (SELECT w % 5 m, count(*) FROM tla_b GROUP BY 1 ORDER BY 2, 1 OFFSET 0) z); }
step cinitplan { BEGIN; DECLARE c CURSOR FOR SELECT q.m, q.count FROM (SELECT w % 5 m, count(*) FROM tla_b GROUP BY 1 ORDER BY 2, 1 LIMIT 3) q WHERE q.m < (SELECT max(z.m) FROM (SELECT w % 5 m, count(*) FROM tla_b GROUP BY 1 ORDER BY 2, 1 OFFSET 0) z); FETCH 1 FROM c; FETCH ALL FROM c; COMMIT; }
step texts { SELECT h.t || 'x' x, count(*) FROM (SELECT 'k' || w % 50 t, count(*) c FROM tla_b GROUP BY 1 ORDER BY 2 DESC, 1 LIMIT 20) h GROUP BY 1 ORDER BY 1; }
step ctexts { BEGIN; DECLARE c CURSOR FOR SELECT h.t || 'x' x, count(*) FROM (SELECT 'k' || w % 50 t, count(*) c FROM tla_b GROUP BY 1 ORDER BY 2 DESC, 1 LIMIT 20) h GROUP BY 1 ORDER BY 1; FETCH 1 FROM c; FETCH ALL FROM c; COMMIT; }
step ties { SELECT h.t || 'x' x, sum(h.c) FROM (SELECT 'k' || w % 7 t, count(*) c FROM tla_b GROUP BY 1 ORDER BY 2 DESC FETCH FIRST 3 ROWS WITH TIES) h GROUP BY 1 ORDER BY 1; }
step cties { BEGIN; DECLARE c CURSOR FOR SELECT h.t || 'x' x, sum(h.c) FROM (SELECT 'k' || w % 7 t, count(*) c FROM tla_b GROUP BY 1 ORDER BY 2 DESC FETCH FIRST 3 ROWS WITH TIES) h GROUP BY 1 ORDER BY 1; FETCH 1 FROM c; FETCH ALL FROM c; COMMIT; }
step distincts { SELECT count(*), count(DISTINCT h.c), count(DISTINCT h.t) FROM (SELECT 'k' || w % 50 t, count(*) c FROM tla_b GROUP BY 1 ORDER BY 2 DESC, 1 LIMIT 20) h; }
step cdistincts { BEGIN; DECLARE c CURSOR FOR SELECT count(*), count(DISTINCT h.c), count(DISTINCT h.t) FROM (SELECT 'k' || w % 50 t, count(*) c FROM tla_b GROUP BY 1 ORDER BY 2 DESC, 1 LIMIT 20) h; FETCH 1 FROM c; FETCH ALL FROM c; COMMIT; }
step fetched { SELECT o.k, x.b FROM tla_o o CROSS JOIN LATERAL (SELECT h.w % 3 f, max(h.b) b FROM (SELECT w, repeat('b', 20) || w b, repeat('c', 200) || w c FROM tla_b ORDER BY w LIMIT 5) h WHERE h.w < o.k GROUP BY 1) x ORDER BY 1, 2; }
step cfetched { BEGIN; DECLARE c CURSOR FOR SELECT o.k, x.b FROM tla_o o CROSS JOIN LATERAL (SELECT h.w % 3 f, max(h.b) b FROM (SELECT w, repeat('b', 20) || w b, repeat('c', 200) || w c FROM tla_b ORDER BY w LIMIT 5) h WHERE h.w < o.k GROUP BY 1) x ORDER BY 1, 2; FETCH 1 FROM c; FETCH ALL FROM c; COMMIT; }
step locked { BEGIN; SELECT k FROM tla_o WHERE k < ANY (SELECT z.m FROM (SELECT w % 7 m, count(*) c FROM tla_b GROUP BY 1 ORDER BY 2 DESC, 1 LIMIT 5) z) ORDER BY k FOR UPDATE; ROLLBACK; }
step shared { BEGIN; SELECT k FROM tla_o WHERE k IN (SELECT z.m FROM (SELECT w % 7 m, count(*) c FROM tla_b GROUP BY 1 ORDER BY 2 DESC, 1 LIMIT 5) z) FOR SHARE; ROLLBACK; }
step merged { BEGIN; MERGE INTO tla_e e USING (SELECT k FROM tla_o WHERE k < ANY (SELECT z.m FROM (SELECT w % 7 m, count(*) c FROM tla_b GROUP BY 1 ORDER BY 2 DESC, 1 LIMIT 5) z)) s ON e.v = s.k WHEN NOT MATCHED THEN INSERT (v) VALUES (s.k); SELECT * FROM tla_e ORDER BY 1; ROLLBACK; }
step sorted { SET enable_hashagg = off; }
step small { RESET enable_hashagg; SET work_mem = '64kB'; }

permutation sortedright csortedright topright ctopright existing cexisting grouped cgrouped initplan cinitplan texts ctexts ties cties distincts cdistincts fetched cfetched locked shared merged sorted sortedright csortedright topright ctopright existing cexisting grouped cgrouped initplan cinitplan texts ctexts ties cties distincts cdistincts fetched cfetched locked shared merged small sortedright csortedright topright ctopright existing cexisting grouped cgrouped initplan cinitplan texts ctexts ties cties distincts cdistincts fetched cfetched locked shared merged
