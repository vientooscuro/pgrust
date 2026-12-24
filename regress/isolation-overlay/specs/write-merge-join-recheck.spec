# An UPDATE or DELETE whose source joins by a merge join (outer, anti, semi) and whose target row another session changed:
# the recheck takes the newest version with the joined rows the statement had, or drops it.

setup
{
  CREATE TABLE mj_t (id int, k int, v int);
  CREATE TABLE mj_a (id int, k int, v int);
  CREATE TABLE mj_b (k int, v int);
  INSERT INTO mj_t SELECT g, g % 4, g FROM generate_series(1, 12) g;
  INSERT INTO mj_a SELECT g, g % 5, g * 10 FROM generate_series(1, 12) g;
  INSERT INTO mj_b VALUES (1, 100), (3, 300), (3, 301), (7, 700);
  ANALYZE mj_t; ANALYZE mj_a; ANALYZE mj_b;
}

teardown { DROP TABLE mj_t, mj_a, mj_b; }

session s1
step b1    { BEGIN; }
step touch { UPDATE mj_t SET v = v + 1000 WHERE id IN (3, 4, 6); }
step out   { UPDATE mj_t SET k = 9 WHERE id IN (3, 4); }
step rekey { UPDATE mj_t SET id = id + 1 WHERE id IN (3, 4); }
step del   { DELETE FROM mj_t WHERE id IN (3, 4); }
step c1    { COMMIT; }

session s2
setup      { SET enable_hashjoin = off; SET enable_nestloop = off; }
step lj    { UPDATE mj_t t SET v = t.v + a.v + coalesce(b.v, 0) FROM mj_a a LEFT JOIN (SELECT DISTINCT ON (k) * FROM mj_b ORDER BY k, v) b ON b.k = a.k WHERE a.id = t.id AND t.k < 4 RETURNING t.*, a.v, b.v; }
step anti  { UPDATE mj_t t SET v = t.v + a.v FROM mj_a a WHERE a.id = t.id AND t.k < 4 AND NOT EXISTS (SELECT FROM mj_b b WHERE b.k = a.k) RETURNING t.*, a.v; }
step semi  { UPDATE mj_t t SET v = t.v + a.v FROM mj_a a WHERE a.id = t.id AND t.k < 4 AND EXISTS (SELECT FROM mj_b b WHERE b.k = a.k) RETURNING t.*, a.v; }
step tanti { UPDATE mj_t t SET v = -t.v WHERE NOT EXISTS (SELECT FROM mj_b b WHERE b.k = t.k) RETURNING t.*; }
step tsemi { UPDATE mj_t t SET v = -t.v WHERE EXISTS (SELECT FROM mj_b b WHERE b.k = t.k) RETURNING t.*; }
step dlj   { DELETE FROM mj_t t USING mj_a a LEFT JOIN mj_b b ON b.k = a.k AND b.v <> 301 WHERE a.id = t.id AND t.k < 4 RETURNING t.*, a.v, b.v; }
step danti { DELETE FROM mj_t t USING mj_a a WHERE a.id = t.id AND t.k < 4 AND NOT EXISTS (SELECT FROM mj_b b WHERE b.k = a.k) RETURNING t.*, a.v; }
step see   { SELECT * FROM mj_t ORDER BY id, k, v; }

permutation b1 touch lj c1 see
permutation b1 out lj c1 see
permutation b1 rekey lj c1 see
permutation b1 del lj c1 see
permutation b1 touch anti c1 see
permutation b1 rekey anti c1 see
permutation b1 touch semi c1 see
permutation b1 out semi c1 see
permutation b1 touch tanti c1 see
permutation b1 out tanti c1 see
permutation b1 touch tsemi c1 see
permutation b1 out tsemi c1 see
permutation b1 touch dlj c1 see
permutation b1 del dlj c1 see
permutation b1 touch danti c1 see
