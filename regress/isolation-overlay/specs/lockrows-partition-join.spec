# A row lock over a partitioned table's join: a LIMIT above the lock counts
# across the Append's arms, a rechecked row included. The last lock is of both
# relations, over the nested loop the planner takes.

setup
{
  CREATE TABLE prt_own (id int PRIMARY KEY, name text);
  CREATE TABLE prt_job (id int, own int, prio int, st text) PARTITION BY RANGE (id);
  CREATE TABLE prt_job0 PARTITION OF prt_job FOR VALUES FROM (0) TO (5);
  CREATE TABLE prt_job1 PARTITION OF prt_job DEFAULT;
  INSERT INTO prt_own SELECT g, 'o' || g FROM generate_series(1, 3) g;
  INSERT INTO prt_job SELECT g, 1 + g % 2, 100 - g, 'new' FROM generate_series(1, 8) g;
}
setup { VACUUM ANALYZE prt_own; }
setup { VACUUM ANALYZE prt_job; }

teardown { DROP TABLE prt_own, prt_job; }

session s1
step b1      { BEGIN; }
step touch1  { UPDATE prt_job SET st = 'new' WHERE id = 1; }
step done1   { UPDATE prt_job SET st = 'done' WHERE id = 1; }
step touch12 { UPDATE prt_job SET st = 'new' WHERE id IN (1, 2); }
step touch5  { UPDATE prt_job SET st = 'new' WHERE id = 5; }
step done5   { UPDATE prt_job SET st = 'done' WHERE id = 5; }
step moved1  { UPDATE prt_job SET own = 3 WHERE id = 1; }
step lock1   { SELECT id FROM prt_job WHERE id = 1 FOR UPDATE; }
step c1      { COMMIT; }

session s2
setup        { SET enable_nestloop = off; SET enable_mergejoin = off; }
step b2      { BEGIN; }
step ser2    { BEGIN ISOLATION LEVEL SERIALIZABLE; }
step xq1     { EXPLAIN (COSTS OFF) SELECT j.id, j.st, o.name FROM prt_job j JOIN prt_own o ON o.id = j.own WHERE j.st = 'new' LIMIT 1 FOR UPDATE OF j; }
step q1      { SELECT j.id, j.st, o.name FROM prt_job j JOIN prt_own o ON o.id = j.own WHERE j.st = 'new' LIMIT 1 FOR UPDATE OF j; }
step q5      { SELECT j.id, j.st, o.name FROM prt_job j JOIN prt_own o ON o.id = j.own WHERE j.st = 'new' LIMIT 5 FOR UPDATE OF j; }
step q3off   { SELECT j.id, j.st, o.name FROM prt_job j JOIN prt_own o ON o.id = j.own WHERE j.st = 'new' LIMIT 3 OFFSET 1 FOR UPDATE OF j; }
step q5off   { SELECT j.id, j.st, o.name FROM prt_job j JOIN prt_own o ON o.id = j.own WHERE j.st = 'new' LIMIT 1 OFFSET 4 FOR UPDATE OF j; }
step q4skip  { SELECT j.id, j.st, o.name FROM prt_job j JOIN prt_own o ON o.id = j.own WHERE j.st = 'new' LIMIT 4 FOR UPDATE OF j SKIP LOCKED; }
step loop    { RESET enable_nestloop; SET enable_hashjoin = off; }
step xboth   { EXPLAIN (COSTS OFF) SELECT j.id, j.st, o.name FROM prt_job j JOIN prt_own o ON o.id = j.own WHERE j.st = 'new' LIMIT 1 FOR UPDATE; }
step both    { SELECT j.id, j.st, o.name FROM prt_job j JOIN prt_own o ON o.id = j.own WHERE j.st = 'new' LIMIT 1 FOR UPDATE; }
step c2      { COMMIT; }

session s3
step free    { SELECT id FROM prt_job ORDER BY id FOR UPDATE SKIP LOCKED; }

permutation xq1 b1 touch1 b2 q1 c1 free c2
permutation b1 done1 b2 q1 c1 free c2
# the second arm goes on from the first one's count, twice rechecked
permutation b1 touch12 b2 q5 c1 free c2
permutation b1 touch5 b2 q5 c1 free c2
permutation b1 done5 b2 q5 c1 free c2
permutation b1 touch12 b2 q3off c1 free c2
permutation b1 touch5 b2 q5off c1 free c2
permutation b1 moved1 b2 q5 c1 free c2
permutation b1 lock1 b2 q4skip free c1 c2
permutation b1 touch1 ser2 q5 c1 c2
permutation loop xboth b1 touch1 b2 both c1 free c2
permutation loop b1 done1 b2 both c1 free c2
permutation loop b1 moved1 b2 both c1 free c2
