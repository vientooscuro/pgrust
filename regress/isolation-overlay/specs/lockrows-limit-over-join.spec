# A row lock over a join or a hashed SubPlan under a LIMIT / OFFSET, its
# EvalPlanQual the runner's: ExecLockRows hands the rechecked row to the Limit,
# which counts it like any other (an OFFSET skips it, the last one ends the
# query before another row is locked). "free" shows which jobs were left
# unlocked.

setup
{
  CREATE TABLE lim_own (id int PRIMARY KEY, name text);
  CREATE TABLE lim_job (id int PRIMARY KEY, own int, prio int, st text);
  CREATE TABLE lim_bad (own int);
  INSERT INTO lim_own SELECT g, 'o' || g FROM generate_series(1, 6) g;
  INSERT INTO lim_job SELECT g, g, 10 * g, 'new' FROM generate_series(1, 6) g;
  INSERT INTO lim_bad VALUES (6);
  CREATE TABLE lim_many (id int PRIMARY KEY, own int, prio int, st text);
  INSERT INTO lim_many SELECT g, 2 - g % 2, 10 * g, 'new' FROM generate_series(1, 12) g;
}
setup { VACUUM ANALYZE lim_own; }
setup { VACUUM ANALYZE lim_job; }
setup { VACUUM ANALYZE lim_bad; }
setup { VACUUM ANALYZE lim_many; }

teardown { DROP TABLE lim_own, lim_job, lim_bad, lim_many; }

session s1
step b1       { BEGIN; }
step touch1   { UPDATE lim_job SET st = 'new' WHERE id = 1; }
step done1    { UPDATE lim_job SET st = 'done' WHERE id = 1; }
step late1    { UPDATE lim_job SET prio = 100 WHERE id = 1; }
step touch12  { UPDATE lim_job SET st = 'new' WHERE id IN (1, 2); }
step done12   { UPDATE lim_job SET st = 'done' WHERE id IN (1, 2); }
step own1     { UPDATE lim_own SET name = 'renamed' WHERE id = 1; }
step moved1   { UPDATE lim_job SET own = 6 WHERE id = 1; }
step lock1    { SELECT id FROM lim_job WHERE id = 1 FOR UPDATE; }
step touchm1  { UPDATE lim_many SET st = 'new' WHERE id = 1; }
step donem1   { UPDATE lim_many SET st = 'done' WHERE id = 1; }
step movedm1  { UPDATE lim_many SET own = 3 WHERE id = 1; }
step c1       { COMMIT; }

session s2
setup         { SET enable_nestloop = off; SET enable_mergejoin = off; }
step nest     { SET enable_nestloop = on; SET enable_hashjoin = off; }
step b2       { BEGIN; }
step rr2      { BEGIN ISOLATION LEVEL REPEATABLE READ; }
step ser2     { BEGIN ISOLATION LEVEL SERIALIZABLE; }
step q1       { SELECT j.id, j.prio, o.name FROM lim_job j JOIN lim_own o ON o.id = j.own WHERE j.st = 'new' ORDER BY j.prio, j.id LIMIT 1 FOR UPDATE; }
step q2       { SELECT j.id, j.prio, o.name FROM lim_job j JOIN lim_own o ON o.id = j.own WHERE j.st = 'new' ORDER BY j.prio, j.id LIMIT 2 FOR UPDATE; }
step q2off    { SELECT j.id, j.prio, o.name FROM lim_job j JOIN lim_own o ON o.id = j.own WHERE j.st = 'new' ORDER BY j.prio, j.id LIMIT 2 OFFSET 1 FOR UPDATE; }
step qoff     { SELECT j.id, j.prio, o.name FROM lim_job j JOIN lim_own o ON o.id = j.own WHERE j.st = 'new' ORDER BY j.prio, j.id OFFSET 4 FOR UPDATE; }
step q2skip   { SELECT j.id, j.prio, o.name FROM lim_job j JOIN lim_own o ON o.id = j.own WHERE j.st = 'new' ORDER BY j.prio, j.id LIMIT 2 FOR UPDATE SKIP LOCKED; }
step q2nowait { SELECT j.id, j.prio, o.name FROM lim_job j JOIN lim_own o ON o.id = j.own WHERE j.st = 'new' ORDER BY j.prio, j.id LIMIT 2 FOR UPDATE NOWAIT; }
step q2share  { SELECT j.id, j.prio, o.name FROM lim_job j JOIN lim_own o ON o.id = j.own WHERE j.st = 'new' ORDER BY j.prio, j.id LIMIT 2 FOR SHARE; }
step prep     { PREPARE lim (int, int) AS SELECT j.id, j.prio, o.name FROM lim_job j JOIN lim_own o ON o.id = j.own WHERE j.st = 'new' ORDER BY j.prio, j.id LIMIT $1 OFFSET $2 FOR UPDATE; }
step ex21     { EXECUTE lim (2, 1); }
step exnull   { EXECUTE lim (NULL, 4); }
step ex0      { EXECUTE lim (0, 0); }
step dealloc  { DEALLOCATE lim; }
step cur      { DECLARE c CURSOR FOR SELECT j.id, j.prio, o.name FROM lim_job j JOIN lim_own o ON o.id = j.own WHERE j.st = 'new' ORDER BY j.prio, j.id LIMIT 2 FOR UPDATE; }
step f1       { FETCH 1 FROM c; }
step f5       { FETCH 5 FROM c; }
step ex2      { SELECT j.id, j.prio FROM lim_job j WHERE j.st = 'new' AND EXISTS (SELECT 1 FROM lim_own o WHERE o.id = j.own AND o.name <> 'o6') ORDER BY j.prio LIMIT 2 FOR UPDATE OF j; }
step ni       { SELECT j.id, j.prio FROM lim_job j WHERE j.st = 'new' AND j.own NOT IN (SELECT own FROM lim_bad) ORDER BY j.prio FOR UPDATE; }
step ni2      { SELECT j.id, j.prio FROM lim_job j WHERE j.st = 'new' AND j.own NOT IN (SELECT own FROM lim_bad) ORDER BY j.prio LIMIT 2 FOR UPDATE; }
step ni2off   { SELECT j.id, j.prio FROM lim_job j WHERE j.st = 'new' AND j.own NOT IN (SELECT own FROM lim_bad) ORDER BY j.prio LIMIT 2 OFFSET 1 FOR UPDATE SKIP LOCKED; }
step memo     { SET enable_nestloop = on; SET enable_hashjoin = off; SET enable_seqscan = off; SET enable_material = off; SET join_collapse_limit = 1; }
step xm2      { EXPLAIN (COSTS OFF) SELECT m.id, m.prio, o.name FROM lim_many m JOIN lim_own o ON o.id = m.own WHERE m.st = 'new' ORDER BY m.prio, m.id LIMIT 2 FOR UPDATE; }
step qm2      { SELECT m.id, m.prio, o.name FROM lim_many m JOIN lim_own o ON o.id = m.own WHERE m.st = 'new' ORDER BY m.prio, m.id LIMIT 2 FOR UPDATE; }
step xthree   { EXPLAIN (COSTS OFF) SELECT m.id, o.name, j.prio FROM lim_many m JOIN lim_own o ON o.id = m.own JOIN lim_job j ON j.id = m.id WHERE m.st = 'new' ORDER BY m.id LIMIT 2 FOR UPDATE; }
step qthree   { SELECT m.id, o.name, j.prio FROM lim_many m JOIN lim_own o ON o.id = m.own JOIN lim_job j ON j.id = m.id WHERE m.st = 'new' ORDER BY m.id LIMIT 2 FOR UPDATE; }
step qm3off   { SELECT m.id, m.prio, o.name FROM lim_many m JOIN lim_own o ON o.id = m.own WHERE m.st = 'new' ORDER BY m.prio, m.id LIMIT 3 OFFSET 1 FOR UPDATE; }
step c2       { COMMIT; }

session s3
step free     { SELECT id FROM lim_job ORDER BY id FOR UPDATE SKIP LOCKED; }
step freem    { SELECT id FROM lim_many ORDER BY id FOR UPDATE SKIP LOCKED; }

# the rechecked row survives: counted in its place, and it may be the last
permutation b1 touch1 b2 q2 c1 free c2
permutation b1 touch1 b2 q1 c1 free c2
permutation b1 touch12 b2 q2 c1 free c2
# it no longer qualifies: the next rows make up the count
permutation b1 done1 b2 q2 c1 free c2
permutation b1 done12 b2 q2 c1 free c2
# its sort key moved: it keeps its place, with the new value
permutation b1 late1 b2 q2 c1 free c2
# the other relation's row changed, or the row joins another one now
permutation b1 own1 b2 q2 c1 free c2
permutation b1 moved1 b2 q2 c1 free c2
# OFFSET skips it (locked all the same), or it follows the skipped ones
permutation b1 touch1 b2 q2off c1 free c2
permutation b1 touch12 b2 q2off c1 free c2
permutation b1 done1 b2 q2off c1 free c2
permutation b1 touch12 b2 qoff c1 free c2
# wait policies and strengths
permutation b1 lock1 b2 q2skip free c1 c2
permutation b1 lock1 b2 q2nowait c2 c1
permutation b1 touch1 b2 q2share c1 free c2
# bind-time bounds, and a cursor that stops between the rows
permutation prep b1 touch12 b2 ex21 c1 free c2 dealloc
permutation prep b1 touch1 b2 exnull c1 free c2 dealloc
permutation prep b1 touch1 b2 ex0 free c1 c2 dealloc
permutation b1 touch12 b2 cur f1 c1 free f5 f5 c2
permutation b1 done1 b2 cur f5 c1 free c2
# a semi-join and a hashed SubPlan
permutation b1 touch1 b2 ex2 c1 free c2
permutation b1 done1 b2 ex2 c1 free c2
permutation b1 touch1 b2 ni c1 c2
permutation b1 moved1 b2 ni c1 c2
permutation b1 touch1 b2 ni2 c1 free c2
permutation b1 moved1 b2 ni2 c1 free c2
permutation b1 lock1 b2 ni2off free c1 c2
# nested loops
permutation nest b1 touch1 b2 q2 c1 free c2
permutation nest b1 done1 b2 q2off c1 free c2
permutation nest b1 lock1 b2 q2skip free c1 c2
# a Memoize below the Sort: the recheck looks its key up in an empty one
permutation memo xm2 b1 touchm1 b2 qm2 c1 freem c2
permutation memo b1 donem1 b2 qm2 c1 freem c2
permutation memo b1 movedm1 b2 qm2 c1 freem c2
permutation memo b1 own1 b2 qm3off c1 freem c2
# another nested loop above it, no Sort
permutation memo xthree b1 touchm1 b2 qthree c1 freem c2
permutation memo b1 donem1 b2 qthree c1 freem c2
permutation memo b1 movedm1 b2 qthree c1 freem c2
permutation memo b1 touch1 b2 qthree c1 free c2
permutation memo b1 own1 b2 qthree c1 freem c2
# a transaction snapshot never rechecks
permutation b1 touch1 rr2 q2 c1 c2
permutation b1 touch1 ser2 q2 c1 c2
permutation b1 lock1 ser2 q2 c1 free c2
permutation b1 touch1 ser2 ni2 c1 c2
