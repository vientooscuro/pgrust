# A nested loop that reads a hash semi or anti join's build rows again for every outer row, with a column of the probe side in
# its join filter: the join ran once and only marked the rows, the reader waited for them in a spool nothing filled. Expected output from PostgreSQL 19.
setup
{
  CREATE TABLE mko_o (k int); INSERT INTO mko_o SELECT generate_series(1, 5);
  CREATE TABLE mko_u (v int, n numeric); INSERT INTO mko_u VALUES (2, 0.50);
  CREATE TABLE mko_b (v int, t text); INSERT INTO mko_b SELECT i % 61, repeat('x', 40) FROM generate_series(1, 63) i;
  ANALYZE mko_o; ANALYZE mko_u; ANALYZE mko_b;
}
teardown { DROP TABLE mko_o, mko_u, mko_b; }

session s
step semi { SELECT o.k, x.* FROM mko_o o CROSS JOIN LATERAL (SELECT z.* FROM (SELECT a.m, b.n FROM (SELECT v % 3 m FROM mko_u WHERE v % 2 = 0) a JOIN (SELECT v % 3 m, n FROM mko_u WHERE v < 10 * (o.k - 1)) b ON a.m = b.m) z WHERE EXISTS (SELECT 1 FROM (SELECT q.m, max(q.c) OVER (PARTITION BY q.m) c FROM (SELECT v % 7 m, v c FROM mko_b) q) w WHERE w.m = z.m)) x ORDER BY 1; }
step anti { SELECT o.k, x.* FROM mko_o o CROSS JOIN LATERAL (SELECT z.* FROM (SELECT a.m, b.n FROM (SELECT v % 3 m FROM mko_u WHERE v % 2 = 0) a JOIN (SELECT v % 3 m, n FROM mko_u WHERE v < 10 * (o.k - 1)) b ON a.m = b.m) z WHERE NOT EXISTS (SELECT 1 FROM (SELECT q.m, max(q.c) OVER (PARTITION BY q.m) c FROM (SELECT v % 7 + 3 m, v c FROM mko_b) q) w WHERE w.m = z.m)) x ORDER BY 1; }
step leftside { SELECT o.k, x.* FROM mko_o o LEFT JOIN LATERAL (SELECT z.* FROM (SELECT a.m, b.n FROM (SELECT v % 3 m FROM mko_u WHERE v % 2 = 0) a JOIN (SELECT v % 3 m, n FROM mko_u WHERE v < 10 * (o.k - 1)) b ON a.m = b.m) z WHERE EXISTS (SELECT 1 FROM (SELECT q.m, max(q.c) OVER (PARTITION BY q.m) c FROM (SELECT v % 7 m, v c FROM mko_b) q) w WHERE w.m = z.m)) x ON true ORDER BY 1; }
step summed { SELECT count(*), sum(x.n) FROM mko_o o CROSS JOIN LATERAL (SELECT z.* FROM (SELECT a.m, b.n FROM (SELECT v % 3 m FROM mko_u WHERE v % 2 = 0) a JOIN (SELECT v % 3 m, n FROM mko_u WHERE v < 10 * (o.k - 1)) b ON a.m = b.m) z WHERE EXISTS (SELECT 1 FROM (SELECT q.m, max(q.c) OVER (PARTITION BY q.m) c FROM (SELECT v % 7 m, v c FROM mko_b) q) w WHERE w.m = z.m)) x; }
step inlist { SELECT o.k, x.* FROM mko_o o CROSS JOIN LATERAL (SELECT z.* FROM (SELECT a.m, b.n FROM (SELECT v % 3 m FROM mko_u WHERE v % 2 = 0) a JOIN (SELECT v % 3 m, n FROM mko_u WHERE v < 10 * (o.k - 1)) b ON a.m = b.m) z WHERE z.m IN (SELECT v % 7 FROM mko_b)) x ORDER BY 1; }
step raising { SELECT o.k, x.* FROM mko_o o CROSS JOIN LATERAL (SELECT z.* FROM (SELECT a.m, b.n FROM (SELECT v % 3 m FROM mko_u WHERE 10 / v = 5) a JOIN (SELECT v % 3 m, n FROM mko_u WHERE v < 10 * (o.k - 1)) b ON a.m = b.m) z WHERE EXISTS (SELECT 1 FROM (SELECT q.m, max(q.c) OVER (PARTITION BY q.m) c FROM (SELECT v % 7 m, v c FROM mko_b) q) w WHERE w.m = z.m)) x ORDER BY 1; }
step raisingprobe { SELECT o.k, x.* FROM mko_o o CROSS JOIN LATERAL (SELECT z.* FROM (SELECT a.m, b.n FROM (SELECT v % 3 m FROM mko_u WHERE v % 2 = 0) a JOIN (SELECT v % 3 m, n FROM mko_u WHERE v < 10 * (o.k - 1)) b ON a.m = b.m) z WHERE EXISTS (SELECT 1 FROM (SELECT q.m, max(q.c) OVER (PARTITION BY q.m) c FROM (SELECT v % 7 m, v c FROM mko_b WHERE 100 / (v + 1) >= 0) q) w WHERE w.m = z.m)) x ORDER BY 1; }
step twice { SELECT o.k, x.* FROM mko_o o CROSS JOIN LATERAL (SELECT z.*, w.k kk FROM (SELECT a.m, b.n FROM (SELECT v % 3 m FROM mko_u WHERE v % 2 = 0) a JOIN (SELECT v % 3 m, n FROM mko_u WHERE v < 10 * (o.k - 1)) b ON a.m = b.m) z JOIN mko_o w ON w.k < 3 WHERE EXISTS (SELECT 1 FROM (SELECT q.m, max(q.c) OVER (PARTITION BY q.m) c FROM (SELECT v % 7 m, v c FROM mko_b) q) w WHERE w.m = z.m)) x ORDER BY 1, 4; }
step nomerge { SET enable_mergejoin = off; SET enable_memoize = off; }
step nohash { SET enable_hashjoin = off; }
step nomat { RESET ALL; SET enable_material = off; }

permutation semi anti leftside summed inlist raising raisingprobe twice nomerge semi anti leftside summed inlist raising raisingprobe twice nohash semi anti leftside summed inlist raising raisingprobe twice nomat semi anti leftside summed inlist raising raisingprobe twice
