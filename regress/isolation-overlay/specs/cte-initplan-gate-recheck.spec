# READ COMMITTED: a row another session changed is checked again. The subquery's CTE stays what the last evaluation left, read
# by the one-time qual's InitPlan or by the body, as in PostgreSQL. Expected output from PostgreSQL 19.
setup
{
  CREATE TABLE cgr_t (id int PRIMARY KEY, k int, v int, note text); CREATE TABLE cgr_g (k int, m int);
  INSERT INTO cgr_g VALUES (1, 10), (2, 20), (2, 15);
}
teardown { DROP TABLE cgr_t, cgr_g; }

session s1
step one { INSERT INTO cgr_t VALUES (1, 1, 100, ''); }
step two { INSERT INTO cgr_t VALUES (1, 1, 10, ''), (2, 2, 100, ''); }
step hit { INSERT INTO cgr_t VALUES (1, 1, 10, ''), (2, 2, 20, ''); }
step b { BEGIN; }
step c1 { UPDATE cgr_t SET k = 2, v = 10 WHERE id = 1; }
step c1b { UPDATE cgr_t SET k = 2, v = 20 WHERE id = 1; }
step c2 { UPDATE cgr_t SET v = 101 WHERE id = 2; }
step c2n { UPDATE cgr_t SET note = 'x' WHERE id = 2; }
step c { COMMIT; }

session s2
step upn { UPDATE cgr_t t SET note = note || 'hit' WHERE NOT EXISTS (WITH c AS MATERIALIZED (SELECT m FROM cgr_g g WHERE g.k = t.k) SELECT 1 FROM c WHERE (SELECT max(m) FROM c) = t.v); }
step upe { UPDATE cgr_t t SET note = note || 'hit' WHERE EXISTS (WITH c AS MATERIALIZED (SELECT m FROM cgr_g g WHERE g.k = t.k) SELECT 1 FROM c WHERE (SELECT max(m) FROM c) = t.v); }
step upt { UPDATE cgr_t t SET note = note || 'hit' WHERE NOT EXISTS (WITH c AS MATERIALIZED (SELECT m FROM cgr_g g WHERE g.k = t.k) SELECT 1 FROM c WHERE (SELECT max(m) FROM c) = t.v AND (SELECT count(*) FROM c) < 3); }
step den { DELETE FROM cgr_t t WHERE NOT EXISTS (WITH c AS MATERIALIZED (SELECT m FROM cgr_g g WHERE g.k = t.k) SELECT 1 FROM c WHERE (SELECT max(m) FROM c) = t.v); }
step dee { DELETE FROM cgr_t t WHERE EXISTS (WITH c AS MATERIALIZED (SELECT m FROM cgr_g g WHERE g.k = t.k) SELECT 1 FROM c WHERE (SELECT max(m) FROM c) = t.v); }
step men { MERGE INTO cgr_t t USING (VALUES (1), (2)) s (id) ON t.id = s.id WHEN MATCHED AND NOT EXISTS (WITH c AS MATERIALIZED (SELECT m FROM cgr_g g WHERE g.k = t.k) SELECT 1 FROM c WHERE (SELECT max(m) FROM c) = t.v) THEN UPDATE SET note = note || 'hit'; }
step fun { SELECT id, k, v, note FROM cgr_t t WHERE NOT EXISTS (WITH c AS MATERIALIZED (SELECT m FROM cgr_g g WHERE g.k = t.k) SELECT 1 FROM c WHERE (SELECT max(m) FROM c) = t.v) FOR UPDATE; }
step fue { SELECT id, k, v, note FROM cgr_t t WHERE EXISTS (WITH c AS MATERIALIZED (SELECT m FROM cgr_g g WHERE g.k = t.k) SELECT 1 FROM c WHERE (SELECT max(m) FROM c) = t.v) FOR UPDATE; }
step exn { UPDATE cgr_t t SET note = note || 'hit' WHERE NOT EXISTS (WITH c AS MATERIALIZED (SELECT m FROM cgr_g g WHERE g.k = t.k) SELECT 1 FROM c WHERE EXISTS (SELECT 1 FROM c WHERE m >= t.v)); }
step exe { DELETE FROM cgr_t t WHERE EXISTS (WITH c AS MATERIALIZED (SELECT m FROM cgr_g g WHERE g.k = t.k) SELECT 1 FROM c WHERE EXISTS (SELECT 1 FROM c WHERE m >= t.v)); }
step sel { SELECT * FROM cgr_t ORDER BY id; }

permutation one b c1 upn c sel
permutation one b c1 upe c sel
permutation one b c1 upt c sel
permutation one b c1 den c sel
permutation one b c1 dee c sel
permutation one b c1 men c sel
permutation one b c1 fue c sel
permutation one b c1 exn c sel
permutation one b c1 exe c sel
permutation one b c1b upn c sel
permutation one b c1b upe c sel
permutation one b c1b upt c sel
permutation one b c1b den c sel
permutation one b c1b dee c sel
permutation one b c1b men c sel
permutation one b c1b fue c sel
permutation one b c1b exn c sel
permutation one b c1b exe c sel
permutation two b c2 upn c sel
permutation two b c2 upe c sel
permutation two b c2 upt c sel
permutation two b c2 den c sel
permutation two b c2 dee c sel
permutation two b c2 men c sel
permutation two b c2 fue c sel
permutation two b c2 exn c sel
permutation two b c2 exe c sel
permutation hit b c2 upn c sel
permutation hit b c2 upe c sel
permutation hit b c2 upt c sel
permutation hit b c2 den c sel
permutation hit b c2 dee c sel
permutation hit b c2 men c sel
permutation hit b c2 fun c sel
permutation hit b c2 exn c sel
permutation two b c2n upn c sel
permutation two b c2n upe c sel
permutation two b c2n upt c sel
permutation two b c2n den c sel
permutation two b c2n dee c sel
permutation two b c2n men c sel
permutation two b c2n fue c sel
permutation two b c2n exn c sel
permutation two b c2n exe c sel
