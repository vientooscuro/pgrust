# A top or a sort over a group kept outside of what each outer row runs again (a LATERAL side, a sublink): it orders pointers
# to the group's rows in its own call's memory. The second outer row's hash table took that memory, the reader followed what
# lay there and the server stopped. Expected output from PostgreSQL 19.
setup
{
  CREATE TABLE tdr_o (k int); INSERT INTO tdr_o SELECT generate_series(1, 6);
  CREATE TABLE tdr_i (v int); INSERT INTO tdr_i SELECT generate_series(0, 4);
  CREATE TABLE tdr_b (v int); INSERT INTO tdr_b SELECT generate_series(0, 60);
  ANALYZE tdr_o; ANALYZE tdr_i; ANALYZE tdr_b;
}
teardown { DROP TABLE tdr_o, tdr_i, tdr_b; }

session s
step grouped { SELECT o.k, x.* FROM tdr_o o CROSS JOIN LATERAL (SELECT h.m, count(*) c FROM (SELECT v % 5 m, sum(v) c FROM tdr_b GROUP BY 1 ORDER BY 2 LIMIT 4) h WHERE h.m < o.k GROUP BY 1) x ORDER BY 1, 2, 3; }
step summed { SELECT o.k, x.* FROM tdr_o o CROSS JOIN LATERAL (SELECT h.m, sum(h.c) c FROM (SELECT v % 5 m, sum(v) c FROM tdr_b GROUP BY 1 ORDER BY 2 LIMIT 4) h WHERE h.m < o.k GROUP BY 1) x ORDER BY 1, 2, 3; }
step sorted { SELECT o.k, x.* FROM tdr_o o CROSS JOIN LATERAL (SELECT h.m, sum(h.c) c FROM (SELECT v % 5 m, sum(v) c FROM tdr_b GROUP BY 1 ORDER BY 2 OFFSET 0) h WHERE h.m < o.k GROUP BY 1) x ORDER BY 1, 2, 3; }
step distinct { SELECT o.k, x.* FROM tdr_o o CROSS JOIN LATERAL (SELECT DISTINCT h.m % 2 p, h.c % 3 q FROM (SELECT v % 5 m, sum(v) c FROM tdr_b GROUP BY 1 ORDER BY 2 LIMIT 4) h WHERE h.m < o.k) x ORDER BY 1, 2, 3; }
step ordered { SELECT o.k, x.* FROM tdr_o o CROSS JOIN LATERAL (SELECT h.m, h.c FROM (SELECT v % 5 m, sum(v) c FROM tdr_b GROUP BY 1 ORDER BY 2 LIMIT 4) h WHERE h.m < o.k ORDER BY 2 DESC OFFSET 0) x ORDER BY 1, 2, 3; }
step nested { SELECT o.k, (SELECT sum(q.n) FROM (SELECT h.m, count(*) n FROM (SELECT v % 5 m, sum(v) c FROM tdr_b GROUP BY 1 ORDER BY 2 LIMIT 4) h WHERE h.m < o.k GROUP BY 1) q) FROM tdr_o o ORDER BY 1; }
step joined { SELECT o.k, x.* FROM tdr_o o CROSS JOIN LATERAL (SELECT i.v, count(h.m) n FROM tdr_i i LEFT JOIN (SELECT v % 5 m, sum(v) c FROM tdr_b GROUP BY 1 ORDER BY 2 LIMIT 4) h ON h.m = i.v AND h.m < o.k GROUP BY 1) x ORDER BY 1, 2, 3; }
step full { SELECT o.k, x.* FROM tdr_o o CROSS JOIN LATERAL (SELECT i.v, sum(j.c) c FROM tdr_i i FULL JOIN (SELECT h.m, h.c FROM (SELECT v % 5 m, sum(v) c FROM tdr_b GROUP BY 1 ORDER BY 2 LIMIT 4) h JOIN tdr_b f ON f.v = h.m WHERE f.v = o.k - 1) j ON j.m = i.v GROUP BY 1) x ORDER BY 1, 2, 3; }
step twice { SELECT o.k, x.* FROM tdr_o o CROSS JOIN LATERAL (SELECT h.m, count(*) c FROM (SELECT v % 5 m, sum(v) c FROM tdr_b GROUP BY 1 ORDER BY 2 LIMIT 4) h JOIN tdr_b b ON b.v % 5 = h.m WHERE b.v < o.k * 9 GROUP BY 1) x ORDER BY 1, 2, 3; }
step nosort { SET enable_sort = off; }
step nohash { RESET enable_sort; SET enable_hashagg = off; }

permutation grouped summed sorted distinct ordered nested joined full twice nosort grouped summed sorted distinct ordered nested joined full twice nohash grouped summed sorted distinct ordered nested joined full twice
