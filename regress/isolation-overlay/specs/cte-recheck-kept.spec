# READ COMMITTED: a row another session changed is checked again by a subquery whose CTE a one-time qual, the body or both read, or
# that the statement itself never evaluated. PostgreSQL's answer or a refusal, never another row. Expected output from PostgreSQL 19.
setup
{
  CREATE TABLE r_t (id int PRIMARY KEY, k int, v int, note text); CREATE TABLE r_g (k int, m int); INSERT INTO r_g VALUES (1, 10), (2, 20), (2, 15);
  CREATE TABLE r_one (x int); INSERT INTO r_one VALUES (1);
}
teardown { DROP TABLE r_t, r_g, r_one; }

session s1
step b { BEGIN; }
step c { COMMIT; }
step i34 { INSERT INTO r_t VALUES (1,1,100,''),(2,2,100,''); }
step u34 { UPDATE r_t SET v = 11 WHERE id = 1; UPDATE r_t SET v = 10 WHERE id = 2; }
step i36o { INSERT INTO r_t VALUES (1,2,20,''); }
step u36o { UPDATE r_t SET k = 1, v = 20 WHERE id = 1; }
step i37 { INSERT INTO r_t VALUES (1,2,20,''); }
step u37 { UPDATE r_t SET note = 'x' WHERE id = 1; }
step i40 { INSERT INTO r_t VALUES (1,1,10,''),(2,2,100,''),(3,1,10,''),(4,2,20,''),(5,2,21,''); }
step u40 { UPDATE r_t SET k = 1, v = 20 WHERE id = 2; }
step i41 { INSERT INTO r_t VALUES (1,1,10,''),(2,2,35,''); }
step u41 { UPDATE r_t SET note = 'x'; }
step i42 { INSERT INTO r_t VALUES (1,1,0,''); }
step u42 { UPDATE r_t SET k = 2, v = 20 WHERE id = 1; }

session s2
step q34 { UPDATE r_t t SET note = 'hit' WHERE v = 100 OR EXISTS (WITH c AS MATERIALIZED (SELECT m FROM r_g g WHERE g.k = t.k) SELECT 1 FROM c WHERE (SELECT max(m) FROM c) = t.v); }
step q36o { UPDATE r_t t SET note = 'hit' WHERE EXISTS (WITH c AS MATERIALIZED (SELECT m FROM r_g g WHERE g.k = t.k) SELECT 1 FROM c WHERE (SELECT m FROM c ORDER BY m LIMIT 1) <= t.v); }
step q37 { UPDATE r_t t SET note = note || 'hit' WHERE EXISTS (WITH c AS MATERIALIZED (SELECT m FROM r_g g WHERE g.k = t.k) SELECT 1 FROM c WHERE (SELECT max(m) FROM c) = t.v AND EXISTS (SELECT 1 FROM c WHERE m > 1)); }
step q40 { UPDATE r_t t SET note = 'hit' WHERE NOT EXISTS (WITH c AS MATERIALIZED (SELECT m FROM r_g g WHERE g.k = t.k) SELECT 1 FROM c WHERE (SELECT max(m) FROM c) = t.v); }
step q41 { MERGE INTO r_t t USING (VALUES (1),(2)) s(id) ON t.id = s.id WHEN MATCHED AND EXISTS (WITH c AS MATERIALIZED (SELECT m FROM r_g g WHERE g.k = t.k) SELECT 1 FROM r_one WHERE (SELECT sum(m) FROM c) = t.v) THEN UPDATE SET note = note || 'hit'; }
step q42 { UPDATE r_t t SET note = 'hit' WHERE v = 0 AND k = 1 OR EXISTS (WITH c AS MATERIALIZED (SELECT m FROM r_g g WHERE g.k = t.k) SELECT 1 FROM c WHERE t.v > 5 AND (SELECT max(m) FROM c) = t.v); }
step sel { SELECT * FROM r_t ORDER BY id; }

permutation i34 b u34 q34 c sel
permutation i36o b u36o q36o c sel
permutation i37 b u37 q37 c sel
permutation i40 b u40 q40 c sel
permutation i41 b u41 q41 c sel
permutation i42 b u42 q42 c sel
