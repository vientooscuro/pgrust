# A row lock over a Sort over a hash join that drains its build side (Right
# Semi, Right): the recheck builds and probes again over the locked row's newest
# version and the other relation's row, and the row keeps its place.

setup
{
  CREATE TABLE drn_own (id int PRIMARY KEY, prio int, st text);
  CREATE TABLE drn_item (id int PRIMARY KEY, own int, st text);
  INSERT INTO drn_own SELECT g, 10 * g, 'new' FROM generate_series(1, 6) g;
  INSERT INTO drn_item SELECT g, 1 + g % 4, 'new' FROM generate_series(1, 16) g;
}
setup { VACUUM ANALYZE drn_own; }
setup { VACUUM ANALYZE drn_item; }

teardown { DROP TABLE drn_own, drn_item; }

session s1
step b1       { BEGIN; }
step touch1   { UPDATE drn_own SET st = 'new' WHERE id = 1; }
step done1    { UPDATE drn_own SET st = 'done' WHERE id = 1; }
step late1    { UPDATE drn_own SET prio = 100 WHERE id = 1; }
step moved1   { UPDATE drn_own SET id = 7 WHERE id = 1; }
step gone1    { UPDATE drn_item SET st = 'done' WHERE own = 1; }
step lock1    { SELECT id FROM drn_own WHERE id = 1 FOR UPDATE; }
step c1       { COMMIT; }

session s2
setup         { SET enable_nestloop = off; SET enable_mergejoin = off; SET enable_hashagg = off; }
step b2       { BEGIN; }
step ser2     { BEGIN ISOLATION LEVEL SERIALIZABLE; }
step xsemi    { EXPLAIN (COSTS OFF) SELECT o.* FROM drn_own o WHERE o.st = 'new' AND EXISTS (SELECT 1 FROM drn_item i WHERE i.own = o.id AND i.st = 'new') ORDER BY o.prio FOR UPDATE OF o; }
step semi     { SELECT o.* FROM drn_own o WHERE o.st = 'new' AND EXISTS (SELECT 1 FROM drn_item i WHERE i.own = o.id AND i.st = 'new') ORDER BY o.prio FOR UPDATE OF o; }
step semiboth { SELECT o.* FROM drn_own o WHERE o.st = 'new' AND EXISTS (SELECT 1 FROM drn_item i WHERE i.own = o.id AND i.st = 'new') ORDER BY o.prio FOR UPDATE; }
step semi2    { SELECT o.* FROM drn_own o WHERE o.st = 'new' AND EXISTS (SELECT 1 FROM drn_item i WHERE i.own = o.id AND i.st = 'new') ORDER BY o.prio LIMIT 2 FOR UPDATE OF o; }
step semiskip { SELECT o.* FROM drn_own o WHERE o.st = 'new' AND EXISTS (SELECT 1 FROM drn_item i WHERE i.own = o.id AND i.st = 'new') ORDER BY o.prio LIMIT 2 FOR UPDATE OF o SKIP LOCKED; }
step xleft    { EXPLAIN (COSTS OFF) SELECT o.*, i.id FROM drn_own o LEFT JOIN drn_item i ON i.own = o.id AND i.id < 9 WHERE o.st = 'new' ORDER BY o.prio, i.id FOR UPDATE OF o; }
step left     { SELECT o.*, i.id FROM drn_own o LEFT JOIN drn_item i ON i.own = o.id AND i.id < 9 WHERE o.st = 'new' ORDER BY o.prio, i.id FOR UPDATE OF o; }
step left3    { SELECT o.*, i.id FROM drn_own o LEFT JOIN drn_item i ON i.own = o.id AND i.id < 9 WHERE o.st = 'new' ORDER BY o.prio, i.id LIMIT 3 FOR UPDATE OF o; }
step c2       { COMMIT; }

session s3
step free     { SELECT id FROM drn_own ORDER BY id FOR UPDATE SKIP LOCKED; }

permutation xsemi b1 touch1 b2 semi c1 free c2
permutation b1 done1 b2 semi c1 free c2
permutation b1 late1 b2 semi c1 c2
permutation b1 moved1 b2 semi c1 c2
permutation b1 gone1 b2 semi c1 c2
permutation b1 gone1 b2 semiboth c1 c2
permutation b1 touch1 b2 semi2 c1 free c2
permutation b1 done1 b2 semi2 c1 free c2
permutation b1 lock1 b2 semiskip free c1 c2
permutation xleft b1 touch1 b2 left c1 c2
permutation b1 done1 b2 left c1 c2
permutation b1 late1 b2 left c1 c2
permutation b1 moved1 b2 left c1 c2
permutation b1 touch1 b2 left3 c1 free c2
permutation b1 moved1 b2 left3 c1 free c2
permutation b1 touch1 ser2 semi c1 c2
permutation b1 lock1 ser2 semi2 c1 free c2
