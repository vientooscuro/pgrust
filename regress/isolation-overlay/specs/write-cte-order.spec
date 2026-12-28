# Two writes of one statement into one table: PostgreSQL runs the statement's own write first, then the data-modifying CTEs
# nothing reads, the later one first, and each leaves a row its own command changed before. And a DELETE in a CTE over a
# join deletes its target's rows, whatever the join scans first. The statement is answered so or refused (0A000).

setup
{
  CREATE TABLE wo (id int PRIMARY KEY, v int);
  INSERT INTO wo VALUES (1, 1);
  CREATE TABLE ws (x int);
  INSERT INTO ws VALUES (5);
  CREATE TABLE wx (x int);
  CREATE TABLE wt (id int PRIMARY KEY, k int);
  CREATE TABLE wj (tid int);
  CREATE TABLE wu (k int);
  CREATE TABLE wd (id int PRIMARY KEY);
  INSERT INTO wt SELECT g, g FROM generate_series(1, 100) g;
  INSERT INTO wj SELECT g FROM generate_series(51, 60) g;
  INSERT INTO wu SELECT g FROM generate_series(1, 2000) g;
  CREATE INDEX ON wu (k);
}
setup { ANALYZE wt; }
setup { ANALYZE wj; }
setup { ANALYZE wu; }

teardown { DROP TABLE wo, ws, wx, wt, wj, wu, wd; }

session s1
step initplan { WITH a AS (UPDATE wo SET v = 100 WHERE id = 1) UPDATE wo SET v = v + (SELECT max(x) FROM ws) WHERE id = 1; }
step delinit { WITH a AS (UPDATE wo SET v = 100 WHERE id = 1) DELETE FROM wo WHERE id = 1 AND v < (SELECT max(x) FROM ws); }
step second { WITH a AS (UPDATE wo SET v = 100 WHERE id = 1), b AS (INSERT INTO wx VALUES (1) RETURNING x) UPDATE wo SET v = v + 7 WHERE id = 1; }
step unread { WITH a AS (UPDATE wo SET v = 1000 WHERE id = 1), b AS (UPDATE wo SET v = 2000 WHERE id = 1) SELECT 1; }
step merge { WITH a AS (UPDATE wo SET v = 100 WHERE id = 1) MERGE INTO wo USING ws ON wo.id = 1 WHEN MATCHED THEN UPDATE SET v = wo.v + (SELECT max(x) FROM ws); }
step upddel { WITH a AS (UPDATE wo SET v = 1000 WHERE id = 1), b AS (DELETE FROM wo WHERE id = 1) SELECT 1; }
step delupd { WITH a AS (DELETE FROM wo WHERE id = 1), b AS (UPDATE wo SET v = 5 WHERE id = 1) SELECT 1; }
step third { WITH a AS (DELETE FROM wo WHERE id = 1 RETURNING id), b AS (INSERT INTO wx SELECT id FROM a) INSERT INTO wo VALUES (1, 9) ON CONFLICT DO NOTHING; }
step off { SET enable_hashjoin = off; SET enable_mergejoin = off; SET enable_hashagg = off; SET enable_sort = off; SET enable_material = off; SET enable_memoize = off; }
step joined { WITH d AS (DELETE FROM wt t USING wj s WHERE t.id = s.tid AND EXISTS (SELECT 1 FROM wu u WHERE u.k = t.k) RETURNING t.id) INSERT INTO wd SELECT id FROM d ON CONFLICT DO NOTHING; }
step gone { SELECT count(*), min(g), max(g), (SELECT count(*) FROM wd) FROM generate_series(1, 100) g WHERE NOT EXISTS (SELECT 1 FROM wt WHERE id = g); }
step rows { SELECT * FROM wo; }

permutation initplan rows
permutation delinit rows
permutation second rows
permutation unread rows
permutation merge rows
permutation upddel rows
permutation delupd rows
permutation third rows
permutation off joined gone
