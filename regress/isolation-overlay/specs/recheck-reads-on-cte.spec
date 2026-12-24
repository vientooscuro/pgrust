# A recheck of a changed row reads a CTE the statement has read in part: the statement reads the CTE on first, so the
# recheck and every later row see its rows once, and an error or a side effect further on comes only from a reader there.

setup
{
  CREATE TABLE ro_t (id int, r int, v bigint);
  INSERT INTO ro_t SELECT g, g, 0 FROM generate_series(1, 9) g;
  ANALYZE ro_t;
}

teardown { DROP TABLE ro_t; }

session s1
step b1    { BEGIN; }
step touch { UPDATE ro_t SET r = r + 2 WHERE id IN (3, 5); }
step far   { UPDATE ro_t SET r = 9000 WHERE id = 3; }
step c1    { COMMIT; }

session s2
step long  { WITH c AS MATERIALIZED (SELECT g AS n FROM generate_series(1, 10000) g) MERGE INTO ro_t t USING (SELECT generate_series(1, 9) AS id OFFSET 0) s ON s.id = t.id WHEN MATCHED THEN UPDATE SET v = (SELECT sum(n) FROM (SELECT n FROM c LIMIT t.r) q); }
step upd   { WITH c AS MATERIALIZED (SELECT g AS n FROM generate_series(1, 10000) g) UPDATE ro_t t SET v = (SELECT count(*) * 100000 + sum(n) FROM (SELECT n FROM c LIMIT t.r) q) FROM (SELECT generate_series(1, 9) AS id OFFSET 0) s WHERE s.id = t.id RETURNING t.*; }
step grow  { WITH c AS MATERIALIZED (SELECT g AS n, 100 / (12 - g) AS d FROM generate_series(1, 20) g) MERGE INTO ro_t t USING (SELECT generate_series(1, 9) AS id OFFSET 0) s ON s.id = t.id WHEN MATCHED THEN UPDATE SET v = (SELECT sum(d) FROM (SELECT d FROM c LIMIT t.r) q) RETURNING t.*; }
step rec   { WITH RECURSIVE c AS (SELECT 1 AS n UNION ALL SELECT n + 1 FROM c) UPDATE ro_t t SET v = (SELECT count(*) * 100000 + sum(n) FROM (SELECT n FROM c LIMIT t.r) q) FROM (SELECT generate_series(1, 9) AS id OFFSET 0) s WHERE s.id = t.id RETURNING t.*; }
step lock  { WITH c AS MATERIALIZED (SELECT g AS n FROM generate_series(1, 10000) g) SELECT t.*, (SELECT sum(n) FROM (SELECT n FROM c LIMIT t.r) q) FROM ro_t t ORDER BY id FOR UPDATE; }
step see   { SELECT * FROM ro_t ORDER BY id; }

permutation b1 touch long c1 see
permutation b1 far long c1 see
permutation b1 touch upd c1 see
permutation b1 far upd c1 see
permutation b1 touch grow c1 see
permutation b1 far grow c1 see
permutation b1 touch rec c1 see
permutation b1 touch lock c1 see
permutation b1 far lock c1 see
