# A FULL or RIGHT join probed by a sort or a top over a group: the reader of the sorted groups lists the group's slot before
# the sort's, and the join's end, which runs its drain on the same pipeline, kept the plan's shorter list. The probe then
# read past the list and the server stopped. Expected output from PostgreSQL 19.
setup
{
  CREATE TABLE ftg_o (k int); INSERT INTO ftg_o VALUES (1), (2), (3), (4);
  CREATE TABLE ftg_i (v int); INSERT INTO ftg_i SELECT generate_series(0, 4);
  CREATE TABLE ftg_b (v int); INSERT INTO ftg_b SELECT generate_series(0, 60);
  ANALYZE ftg_o; ANALYZE ftg_i; ANALYZE ftg_b;
}
teardown { DROP TABLE ftg_o, ftg_i, ftg_b; }

session s
step full { SELECT o.k, x.* FROM ftg_o o CROSS JOIN LATERAL (SELECT sum(i.c), count(*) FROM ftg_i a FULL JOIN (SELECT h.m, h.c FROM (SELECT v % 5 m, sum(v) c FROM ftg_b GROUP BY 1 ORDER BY 2 LIMIT 4) h JOIN ftg_b f ON f.v = h.m WHERE f.v = o.k - 1) i ON i.m = a.v) x ORDER BY 1; }
step counted { SELECT o.k, x.* FROM ftg_o o CROSS JOIN LATERAL (SELECT count(*) FROM ftg_i a FULL JOIN (SELECT h.m, h.c FROM (SELECT v % 5 m, sum(v) c FROM ftg_b GROUP BY 1 ORDER BY 2 LIMIT 4) h JOIN ftg_b f ON f.v = h.m WHERE f.v = o.k - 1) i ON i.m = a.v) x ORDER BY 1; }
step sorted { SELECT o.k, x.* FROM ftg_o o CROSS JOIN LATERAL (SELECT sum(i.c), count(*) FROM ftg_i a FULL JOIN (SELECT h.m, h.c FROM (SELECT v % 5 m, sum(v) c FROM ftg_b GROUP BY 1 ORDER BY 2 OFFSET 0) h JOIN ftg_b f ON f.v = h.m WHERE f.v = o.k - 1) i ON i.m = a.v) x ORDER BY 1; }
step sets { SELECT o.k, x.* FROM ftg_o o CROSS JOIN LATERAL (SELECT sum(i.c), count(*) FROM ftg_i a FULL JOIN (SELECT h.m, h.c FROM (SELECT v % 5 m, v % 2 n, sum(v) c FROM ftg_b GROUP BY GROUPING SETS ((1, 2), (1)) ORDER BY 3, 1, 2 LIMIT 9) h JOIN ftg_b f ON f.v = h.m WHERE f.v = o.k - 1) i ON i.m = a.v) x ORDER BY 1; }
step filtered { SELECT o.k, x.* FROM ftg_o o CROSS JOIN LATERAL (SELECT sum(i.c), count(*) FROM (SELECT v FROM ftg_i WHERE v < o.k) a LEFT JOIN (SELECT h.m, h.c FROM (SELECT v % 5 m, sum(v) c FROM ftg_b GROUP BY 1 ORDER BY 2 LIMIT 4) h JOIN ftg_b f ON f.v = h.m WHERE f.v = o.k - 1) i ON i.m = a.v) x ORDER BY 1; }
step anti { SELECT o.k, (SELECT count(*) FROM ftg_i a WHERE a.v < o.k AND NOT EXISTS (SELECT 1 FROM (SELECT h.m, h.c FROM (SELECT v % 5 m, sum(v) c FROM ftg_b GROUP BY 1 ORDER BY 2 LIMIT 4) h JOIN ftg_b f ON f.v = h.m WHERE f.v = o.k - 1) i WHERE i.m = a.v)) FROM ftg_o o ORDER BY 1; }
step semi { SELECT o.k, (SELECT count(*) FROM ftg_i a WHERE a.v < o.k AND EXISTS (SELECT 1 FROM (SELECT h.m, h.c FROM (SELECT v % 5 m, sum(v) c FROM ftg_b GROUP BY 1 ORDER BY 2 LIMIT 4) h JOIN ftg_b f ON f.v = h.m WHERE f.v = o.k - 1) i WHERE i.m = a.v)) FROM ftg_o o ORDER BY 1; }
step top { SELECT a.v, i.m, i.c FROM ftg_i a FULL JOIN (SELECT h.m, h.c FROM (SELECT v % 5 m, sum(v) c FROM ftg_b GROUP BY 1 ORDER BY 2 LIMIT 4) h JOIN ftg_b f ON f.v = h.m WHERE f.v < 9) i ON i.m = a.v ORDER BY 1, 2; }
step hash { SET enable_nestloop = off; SET enable_mergejoin = off; }
step nest { RESET enable_nestloop; SET join_collapse_limit = 1; }

permutation full counted sorted sets filtered anti semi top hash full counted sorted sets filtered anti semi top nest full counted sorted sets filtered anti semi top
