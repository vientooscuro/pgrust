# WHERE CURRENT OF a row another session changed: the write waits, then takes the row's newest version as it is (TidRecheck:
# CURRENT OF rechecks nothing), never the old one the cursor is still on. A deleted row is none, a row moved to another
# partition and a REPEATABLE READ writer are errors.

setup
{
  CREATE TABLE cu (id int PRIMARY KEY, v int);
  INSERT INTO cu SELECT g, 0 FROM generate_series(1, 20) g;
  CREATE TABLE cp (id int, v int) PARTITION BY RANGE (id);
  CREATE TABLE cp0 PARTITION OF cp FOR VALUES FROM (0) TO (100);
  CREATE TABLE cp1 PARTITION OF cp FOR VALUES FROM (100) TO (200);
  INSERT INTO cp SELECT g, 0 FROM generate_series(1, 20) g;
  CREATE TABLE cn (n int);
}

teardown { DROP TABLE cu, cp, cn; }

session s1
step b { BEGIN ISOLATION LEVEL READ COMMITTED; }
step rr { BEGIN ISOLATION LEVEL REPEATABLE READ; }
step cur { DECLARE c CURSOR FOR SELECT * FROM cu WHERE id = 12; FETCH 1 FROM c; }
step curlock { DECLARE c CURSOR FOR SELECT * FROM cu WHERE id = 12 FOR UPDATE; FETCH 1 FROM c; }
step curjoin { DECLARE c CURSOR FOR SELECT a.* FROM cu a JOIN cp ON cp.id = a.id WHERE a.id = 12; FETCH 1 FROM c; }
step curpart { DECLARE c CURSOR FOR SELECT * FROM cp WHERE id >= 12; FETCH 1 FROM c; }
step upd { UPDATE cu SET v = v + 1 WHERE CURRENT OF c RETURNING *; }
step del { DELETE FROM cu WHERE CURRENT OF c RETURNING *; }
step updpart { UPDATE cp SET v = v + 1 WHERE CURRENT OF c RETURNING *; }
step loop { DO $$ DECLARE n int; c CURSOR FOR SELECT * FROM cu WHERE id = 12; BEGIN FOR r IN c LOOP UPDATE cu SET v = v + 1 WHERE CURRENT OF c; GET DIAGNOSTICS n = ROW_COUNT; INSERT INTO cn VALUES (n); END LOOP; END $$; }
step c { COMMIT; }
step rows { SELECT * FROM cu WHERE id = 12 OR v <> 0; SELECT tableoid::regclass, * FROM cp WHERE id IN (12, 150) OR v <> 0; SELECT * FROM cn; }

session s2
setup { BEGIN; }
step change { UPDATE cu SET v = 100 WHERE id = 12; }
step again { UPDATE cu SET v = v + 100 WHERE id = 12; }
step drop { DELETE FROM cu WHERE id = 12; }
step changepart { UPDATE cp SET v = 100 WHERE id = 12; }
step move { UPDATE cp SET id = 150 WHERE id = 12; }
step c2 { COMMIT; }
step a2 { ROLLBACK; }

permutation b cur change upd c2 c rows
permutation b cur change again upd c2 c rows
permutation b cur change c2 upd c rows
permutation b cur change upd a2 c rows
permutation b cur drop upd c2 c rows
permutation b cur change del c2 c rows
permutation b curlock change upd c c2 rows
permutation b curjoin change upd c2 c rows
permutation b curpart changepart updpart c2 c rows
permutation b curpart move updpart c2 c rows
permutation b change loop c2 c rows
permutation rr cur change upd c2 c rows
