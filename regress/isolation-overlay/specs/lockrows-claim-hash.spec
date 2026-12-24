# A job-queue claim: a write joined to the rows a LIMIT .. FOR UPDATE took. The
# planner may hash the claimed rows (the target the probe side), as PostgreSQL
# does over a small queue or a large batch. The claim waits for a job another
# transaction updates, so the write finds its target's old version, and its own
# recheck joins the newest one to the claimed row again.

setup
{
  CREATE TABLE clm_job (id int PRIMARY KEY, prio int, st text, n int);
  CREATE TABLE clm_few (id int PRIMARY KEY, prio int, st text, n int);
  INSERT INTO clm_job SELECT g, g % 10, 'new', 0 FROM generate_series(1, 40) g;
  INSERT INTO clm_few SELECT g, g, 'new', 0 FROM generate_series(1, 3) g;
}
setup { VACUUM ANALYZE clm_job; }
setup { VACUUM ANALYZE clm_few; }

teardown { DROP TABLE clm_job, clm_few; }

session s1
step b1      { BEGIN; }
step touch   { UPDATE clm_job SET n = 100 WHERE id = 10; }
step done    { UPDATE clm_job SET st = 'done' WHERE id = 10; }
step late    { UPDATE clm_job SET prio = 9 WHERE id = 10; }
step gone    { DELETE FROM clm_job WHERE id = 10; }
step few     { UPDATE clm_few SET n = 100 WHERE id = 1; }
step fewdone { UPDATE clm_few SET st = 'done' WHERE id = 1; }
# the same claim from another worker
step mine    { WITH c AS (SELECT id, n FROM clm_job WHERE st = 'new' ORDER BY prio, id LIMIT 3 FOR UPDATE) UPDATE clm_job t SET st = 'run', n = t.n + 1 FROM c WHERE t.id = c.id RETURNING t.id, t.n, c.n AS was; }
step mineall { WITH c AS (SELECT id, n FROM clm_few WHERE st = 'new' ORDER BY prio, id LIMIT 10 FOR UPDATE) UPDATE clm_few t SET st = 'run', n = t.n + 1 FROM c WHERE t.id = c.id RETURNING t.id, t.n, c.n AS was; }
step c1      { COMMIT; }
step rb1     { ROLLBACK; }

session s2
step b2      { BEGIN; }
step xclaim  { EXPLAIN (COSTS OFF) WITH c AS (SELECT id, n FROM clm_job WHERE st = 'new' ORDER BY prio, id LIMIT 3 FOR UPDATE) UPDATE clm_job t SET st = 'run', n = t.n + 1 FROM c WHERE t.id = c.id RETURNING t.id, t.n, c.n AS was; }
step claim   { WITH c AS (SELECT id, n FROM clm_job WHERE st = 'new' ORDER BY prio, id LIMIT 3 FOR UPDATE) UPDATE clm_job t SET st = 'run', n = t.n + 1 FROM c WHERE t.id = c.id RETURNING t.id, t.n, c.n AS was; }
step skip    { WITH c AS (SELECT id, n FROM clm_job WHERE st = 'new' ORDER BY prio, id LIMIT 3 FOR UPDATE SKIP LOCKED) UPDATE clm_job t SET st = 'run', n = t.n + 1 FROM c WHERE t.id = c.id RETURNING t.id, t.n, c.n AS was; }
step now     { WITH c AS (SELECT id, n FROM clm_job WHERE st = 'new' ORDER BY prio, id LIMIT 3 FOR UPDATE NOWAIT) UPDATE clm_job t SET st = 'run', n = t.n + 1 FROM c WHERE t.id = c.id RETURNING t.id, t.n, c.n AS was; }
step allnow  { WITH c AS (SELECT id, n FROM clm_few WHERE st = 'new' ORDER BY prio, id LIMIT 10 FOR UPDATE NOWAIT) UPDATE clm_few t SET st = 'run', n = t.n + 1 FROM c WHERE t.id = c.id RETURNING t.id, t.n, c.n AS was; }
step allskip { WITH c AS (SELECT id, n FROM clm_few WHERE st = 'new' ORDER BY prio, id LIMIT 10 FOR UPDATE SKIP LOCKED) UPDATE clm_few t SET st = 'run', n = t.n + 1 FROM c WHERE t.id = c.id RETURNING t.id, t.n, c.n AS was; }
step sub     { UPDATE clm_job t SET st = 'run', n = t.n + 1 FROM (SELECT id, n FROM clm_job WHERE st = 'new' ORDER BY prio, id LIMIT 3 FOR UPDATE) c WHERE t.id = c.id RETURNING t.id, t.n, c.n AS was; }
step del     { WITH c AS (SELECT id, n FROM clm_job WHERE st = 'new' ORDER BY prio, id LIMIT 3 FOR UPDATE) DELETE FROM clm_job t USING c WHERE t.id = c.id RETURNING t.id, t.n, c.n AS was; }
# more jobs asked for than the queue holds
step all     { WITH c AS (SELECT id, n FROM clm_few WHERE st = 'new' ORDER BY prio, id LIMIT 10 FOR UPDATE) UPDATE clm_few t SET st = 'run', n = t.n + 1 FROM c WHERE t.id = c.id RETURNING t.id, t.n, c.n AS was; }
step alldel  { WITH c AS (SELECT id, n FROM clm_few WHERE st = 'new' ORDER BY prio, id LIMIT 10 FOR UPDATE) DELETE FROM clm_few t USING c WHERE t.id = c.id RETURNING t.id, t.n, c.n AS was; }
step run     { SELECT * FROM clm_job WHERE st <> 'new' OR n > 0 ORDER BY id; }
step runfew  { SELECT * FROM clm_few ORDER BY id; }
step c2      { COMMIT; }

permutation xclaim b1 touch b2 claim c1 run c2
permutation b1 done b2 claim c1 run c2
permutation b1 late b2 claim c1 run c2
permutation b1 gone b2 claim c1 run c2
permutation b1 touch b2 skip run c2 c1
permutation b1 touch b2 sub c1 run c2
permutation b1 done b2 sub c1 run c2
permutation b1 touch b2 del c1 run c2
permutation b1 done b2 del c1 run c2
permutation b1 few b2 all c1 runfew c2
permutation b1 fewdone b2 all c1 runfew c2
permutation b1 few b2 alldel c1 runfew c2
permutation b1 touch b2 now c2 c1
permutation b1 few b2 allnow c2 c1
permutation b1 few b2 allskip runfew c2 c1
permutation b2 now run c2
# two workers at once
permutation b1 mine b2 claim c1 run c2
permutation b1 mine b2 claim rb1 run c2
permutation b1 mine b2 skip c1 run c2
permutation b1 mine b2 now c2 c1
permutation b1 mineall b2 all c1 runfew c2
permutation b1 mineall b2 all rb1 runfew c2
