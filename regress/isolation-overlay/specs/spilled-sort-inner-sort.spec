# A sort that spilled, read a row at a time, with a subquery per row that sorts too: an inner sort without rows moved the place
# where the outer's runs are read back, so its rows came again and others never. Expected output from PostgreSQL 19.
setup
{
  CREATE TABLE ssn_g (v int); INSERT INTO ssn_g SELECT generate_series(1, 6000);
  CREATE TABLE ssn_x (a int, b int); INSERT INTO ssn_x SELECT i % 9 + 1, i FROM generate_series(1, 27) i; ANALYZE ssn_g; ANALYZE ssn_x;
}
teardown { DROP TABLE ssn_g, ssn_x; }

session s
step small { SET work_mem = '64kB'; }
step large { SET work_mem = '64MB'; }
step top { SELECT m, c, (SELECT b FROM ssn_x WHERE a = q.m ORDER BY b DESC LIMIT 1) b FROM (SELECT v % 40 m, v c FROM ssn_g ORDER BY 1, 2 DESC OFFSET 0) q WHERE c % 150 = 0; }
step toplist { SELECT m, c FROM (SELECT v % 40 m, v c FROM ssn_g ORDER BY 1, 2 DESC OFFSET 0) q WHERE c % 150 = 0 AND NOT EXISTS (SELECT 1 FROM (SELECT a % 7 k FROM ssn_x WHERE a = q.m ORDER BY 1 LIMIT 3) s WHERE s.k = q.m); }
step sorted { SELECT m, c, ARRAY(SELECT b FROM ssn_x WHERE a = q.m ORDER BY b) l FROM (SELECT v % 40 m, v c FROM ssn_g ORDER BY 1, 2 DESC OFFSET 0) q WHERE c % 150 = 0; }
step lateral { SELECT m, c, x.b FROM (SELECT v % 40 m, v c FROM ssn_g ORDER BY 1, 2 DESC OFFSET 0) q LEFT JOIN LATERAL (SELECT b FROM ssn_x WHERE a = q.m ORDER BY b DESC LIMIT 1) x ON true WHERE c % 150 = 0; }
step distincton { SELECT m, c, (SELECT b FROM ssn_x WHERE a = q.m ORDER BY b DESC LIMIT 1) b FROM (SELECT DISTINCT ON (v % 40) v % 40 m, v c FROM ssn_g ORDER BY 1, v DESC) q; }
step firstrows { SELECT m, c, (SELECT b FROM ssn_x WHERE a = q.m ORDER BY b DESC LIMIT 1) b FROM (SELECT v % 40 m, v c FROM ssn_g ORDER BY 1, 2 DESC OFFSET 0) q LIMIT 5 OFFSET 700; }
step bothspill { SELECT m, c, (SELECT sum(z * r) FROM (SELECT v z, row_number() OVER () r FROM (SELECT v FROM ssn_g WHERE v % 13 < q.m ORDER BY v DESC OFFSET 0) i) j) n FROM (SELECT v % 5 m, v c FROM ssn_g ORDER BY v % 97, v OFFSET 0) q WHERE q.c % 250 = 0; }
step bothsort { SELECT m, c, (SELECT v FROM (SELECT v FROM ssn_g WHERE v % 13 < q.m ORDER BY v DESC OFFSET 0) i WHERE v < q.c LIMIT 1) n FROM (SELECT v % 5 m, v c FROM ssn_g ORDER BY v % 97, v OFFSET 0) q WHERE q.c % 250 = 0; }
step texts { SELECT m, c, length(t), (SELECT b FROM ssn_x WHERE a = q.m ORDER BY b DESC LIMIT 1) b FROM (SELECT v % 40 m, v c, repeat('y', v % 60) t FROM ssn_g ORDER BY 1, 2 DESC OFFSET 0) q WHERE c % 150 = 0; }
step fetched { BEGIN; DECLARE c CURSOR FOR SELECT m, c, (SELECT b FROM ssn_x WHERE a = q.m ORDER BY b DESC LIMIT 1) b FROM (SELECT v % 40 m, v c FROM ssn_g ORDER BY 1, 2 DESC OFFSET 0) q; FETCH 2 FROM c; MOVE 400 IN c; FETCH 2 FROM c; MOVE 3000 IN c; FETCH 2 FROM c; COMMIT; }
step big { SELECT id, k, (SELECT b FROM ssn_x WHERE a = k % 20 ORDER BY b DESC LIMIT 1) b FROM (SELECT i id, ((i::bigint * 7919) % 1000003)::int k FROM generate_series(1, 200000) i ORDER BY 2 OFFSET 0) q WHERE id % 8000 = 0; }

permutation big small top toplist sorted lateral distincton firstrows bothspill bothsort texts fetched large top toplist sorted lateral distincton firstrows bothspill bothsort texts fetched
