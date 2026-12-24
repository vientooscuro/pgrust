# MERGE whose source joins its own relations first (an outer, an anti or an inner join), over a plain and a partitioned
# target: a matched row the other session changes is rechecked with the source row the statement read; moved away, it
# becomes a row of WHEN NOT MATCHED.

setup
{
  CREATE TABLE mj_t (id int, k int, v int);
  CREATE TABLE mj_p (id int, k int, v int) PARTITION BY RANGE (id);
  CREATE TABLE mj_p0 PARTITION OF mj_p FOR VALUES FROM (MINVALUE) TO (6);
  CREATE TABLE mj_p1 PARTITION OF mj_p DEFAULT;
  CREATE TABLE mj_a (id int, v int);
  CREATE TABLE mj_x (id int, v int);
  INSERT INTO mj_t SELECT g, g % 3, g FROM generate_series(1, 10) g;
  INSERT INTO mj_p SELECT * FROM mj_t;
  INSERT INTO mj_a SELECT g, g * 10 FROM generate_series(1, 12) g;
  INSERT INTO mj_x SELECT g * 2, g * 100 FROM generate_series(1, 300) g;
  ANALYZE mj_t; ANALYZE mj_p; ANALYZE mj_a; ANALYZE mj_x;
}

teardown { DROP TABLE mj_t, mj_p, mj_a, mj_x; }

session s1
step b1     { BEGIN; }
step touch  { UPDATE mj_t SET v = v + 1000 WHERE id IN (3, 4); UPDATE mj_p SET v = v + 1000 WHERE id IN (3, 4); }
step out    { UPDATE mj_t SET k = 9 WHERE id IN (3, 4); UPDATE mj_p SET k = 9 WHERE id IN (3, 4); }
step rekey  { UPDATE mj_t SET id = 100 WHERE id = 4; UPDATE mj_p SET id = -1 WHERE id = 4; }
step gone   { DELETE FROM mj_x WHERE id = 4; INSERT INTO mj_x VALUES (3, 1); }
step c1     { COMMIT; }

session s2
setup       { SET enable_mergejoin = off; SET enable_nestloop = off; }
step left   { MERGE INTO mj_t t USING (SELECT a.id, coalesce(x.v, -1) AS v FROM mj_a a LEFT JOIN mj_x x ON x.id = a.id) s ON s.id = t.id WHEN MATCHED AND t.k < 3 THEN UPDATE SET v = s.v; }
step lefti  { MERGE INTO mj_t t USING (SELECT a.id, coalesce(x.v, -1) AS v FROM mj_a a LEFT JOIN mj_x x ON x.id = a.id) s ON s.id = t.id WHEN MATCHED AND t.k < 3 THEN UPDATE SET v = s.v WHEN NOT MATCHED THEN INSERT VALUES (s.id, 7, s.v); }
step anti   { MERGE INTO mj_t t USING (SELECT * FROM mj_a a WHERE NOT EXISTS (SELECT FROM mj_x x WHERE x.id = a.id)) s ON s.id = t.id WHEN MATCHED AND t.k < 3 THEN DELETE WHEN NOT MATCHED THEN INSERT VALUES (s.id, 7, s.v); }
step join   { MERGE INTO mj_t t USING (SELECT a.id, x.v FROM mj_a a JOIN mj_x x ON x.id = a.id) s ON s.id = t.id WHEN MATCHED AND t.k = 1 THEN UPDATE SET v = s.v WHEN MATCHED THEN DELETE; }
step leftp  { MERGE INTO mj_p t USING (SELECT a.id, coalesce(x.v, -1) AS v FROM mj_a a LEFT JOIN mj_x x ON x.id = a.id) s ON s.id = t.id WHEN MATCHED AND t.k < 3 THEN UPDATE SET v = s.v WHEN NOT MATCHED THEN INSERT VALUES (s.id, 7, s.v); }
step seet   { SELECT * FROM mj_t ORDER BY id, k, v; }
step seep   { SELECT tableoid::regclass, * FROM mj_p ORDER BY id, k, v; }

permutation b1 touch left c1 seet
permutation b1 out left c1 seet
permutation b1 rekey left c1 seet
permutation b1 touch gone left c1 seet
permutation b1 touch lefti c1 seet
permutation b1 rekey lefti c1 seet
permutation b1 out lefti c1 seet
permutation b1 rekey anti c1 seet
permutation b1 touch anti c1 seet
permutation b1 touch join c1 seet
permutation b1 rekey join c1 seet
permutation b1 touch leftp c1 seep
permutation b1 rekey leftp c1 seep
