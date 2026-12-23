# An UPDATE or DELETE whose rows come through a LEFT JOIN, an anti join or a NOT IN: the target joined before the outer
# join, hashed past it, or partitioned. The recheck reads the target's newest version against the source rows the
# statement read; a row it met no match for stays unmatched, whatever the other session committed since.

setup
{
  CREATE TABLE wl_t (id int, k int, v int);
  CREATE TABLE wl_p (id int, k int, v int) PARTITION BY RANGE (id);
  CREATE TABLE wl_p0 PARTITION OF wl_p FOR VALUES FROM (MINVALUE) TO (8);
  CREATE TABLE wl_p1 PARTITION OF wl_p DEFAULT;
  CREATE TABLE wl_a (id int, v int);
  CREATE TABLE wl_x (id int, v int);
  INSERT INTO wl_t SELECT g, g % 3, g FROM generate_series(1, 12) g;
  INSERT INTO wl_p SELECT * FROM wl_t;
  INSERT INTO wl_a SELECT g, g * 10 FROM generate_series(1, 30) g;
  INSERT INTO wl_x SELECT g * 2, g * 100 FROM generate_series(1, 400) g;
  INSERT INTO wl_x VALUES (6, 601);
  CREATE TABLE wl_s (id int, v int);
  CREATE TABLE wl_xp (id int, v int) PARTITION BY RANGE (id);
  CREATE TABLE wl_xp0 PARTITION OF wl_xp FOR VALUES FROM (MINVALUE) TO (5);
  CREATE TABLE wl_xp1 PARTITION OF wl_xp DEFAULT;
  CREATE TABLE wl_n (id int);
  CREATE TABLE wl_i (id int, k int, v int);
  CREATE TABLE wl_i1 () INHERITS (wl_i);
  INSERT INTO wl_s SELECT g, g * 10 FROM generate_series(3, 6) g;
  INSERT INTO wl_xp SELECT * FROM wl_x;
  INSERT INTO wl_n VALUES (4), (NULL);
  INSERT INTO wl_i SELECT * FROM wl_t WHERE id < 4;
  INSERT INTO wl_i1 SELECT * FROM wl_t WHERE id >= 4;
  ANALYZE wl_s; ANALYZE wl_xp; ANALYZE wl_n; ANALYZE wl_i; ANALYZE wl_i1;
  ANALYZE wl_t; ANALYZE wl_p; ANALYZE wl_a; ANALYZE wl_x;
}

teardown { DROP TABLE wl_t, wl_p, wl_a, wl_x, wl_s, wl_xp, wl_n, wl_i, wl_i1; }

session s1
step b1     { BEGIN; }
step touch  { UPDATE wl_t SET v = v + 1000 WHERE id IN (3, 4, 6); UPDATE wl_p SET v = v + 1000 WHERE id IN (3, 4, 6); }
step out    { UPDATE wl_t SET k = 9 WHERE id IN (3, 4); UPDATE wl_p SET k = 9 WHERE id IN (3, 4); }
step rekey  { UPDATE wl_t SET id = id + 1 WHERE id IN (3, 4); }
step gone   { DELETE FROM wl_x WHERE id IN (4, 6); }
step new    { INSERT INTO wl_x VALUES (3, 1); }
step amove  { UPDATE wl_a SET id = id + 1000 WHERE id = 4; }
step del    { DELETE FROM wl_t WHERE id IN (3, 4); }
step xpgone { DELETE FROM wl_xp WHERE id IN (4, 6); INSERT INTO wl_xp VALUES (5, 1); }
step inull  { INSERT INTO wl_x VALUES (NULL, 1); }
step itouch { UPDATE wl_i SET v = v + 1000 WHERE id IN (3, 5); }
step irekey { UPDATE wl_i SET id = id + 100 WHERE id IN (3, 5); }
step idel   { DELETE FROM wl_i WHERE id IN (3, 5); }
step c1     { COMMIT; }

session s2
setup       { SET enable_mergejoin = off; SET enable_nestloop = off; }
step left   { UPDATE wl_t t SET v = coalesce(x.v, -1) FROM wl_a a LEFT JOIN wl_x x ON x.id = a.id WHERE a.id = t.id AND t.k < 3; }
step leftp  { UPDATE wl_p t SET v = coalesce(x.v, -1) FROM wl_a a LEFT JOIN wl_x x ON x.id = a.id WHERE a.id = t.id AND t.k < 3; }
step lnull  { DELETE FROM wl_t t USING wl_a a LEFT JOIN wl_x x ON x.id = a.id WHERE a.id = t.id AND x.id IS NULL AND t.k < 3; }
step lnullp { DELETE FROM wl_p t USING wl_a a LEFT JOIN wl_x x ON x.id = a.id WHERE a.id = t.id AND x.id IS NULL AND t.k < 3; }
step anti   { UPDATE wl_t t SET v = -v WHERE NOT EXISTS (SELECT FROM wl_x x WHERE x.id = t.id AND x.v > t.k) AND t.k < 3; }
step notin  { UPDATE wl_p t SET v = -v WHERE id NOT IN (SELECT id FROM wl_x) AND t.k < 3; }
step later  { UPDATE wl_t t SET v = -v WHERE NOT EXISTS (SELECT FROM wl_x x WHERE x.id > t.id * 100) AND t.k < 3; }
step jcl    { SET join_collapse_limit = 1; SET from_collapse_limit = 1; }
step xpastn { EXPLAIN (COSTS OFF) DELETE FROM wl_t t USING wl_a a LEFT JOIN wl_x x ON x.id = a.id WHERE a.id = t.id AND x.id IS NULL AND t.k < 3; }
step xpast  { EXPLAIN (COSTS OFF) UPDATE wl_t t SET v = coalesce(x.v, -1) FROM wl_a a LEFT JOIN wl_x x ON x.id = a.id WHERE a.id = t.id AND t.k < 3; }
step past   { UPDATE wl_t t SET v = coalesce(x.v, -1) FROM wl_a a LEFT JOIN wl_x x ON x.id = a.id WHERE a.id = t.id AND t.k < 3; }
step pastn  { DELETE FROM wl_t t USING wl_a a LEFT JOIN wl_x x ON x.id = a.id WHERE a.id = t.id AND x.id IS NULL AND t.k < 3; }
step xpart  { UPDATE wl_t t SET v = coalesce(x.v, -1) FROM wl_a a LEFT JOIN wl_xp x ON x.id = a.id WHERE a.id = t.id AND t.k < 3; }
step innull { UPDATE wl_t t SET v = -v WHERE id NOT IN (SELECT id FROM wl_n) AND t.k < 3; }
step inlate { UPDATE wl_t t SET v = -v WHERE id NOT IN (SELECT id FROM wl_x) AND t.k < 3; }
step mrg    { MERGE INTO wl_i t USING wl_s s ON s.id = t.id WHEN MATCHED THEN UPDATE SET v = s.v WHEN NOT MATCHED THEN INSERT VALUES (s.id, 7, s.v); }
step seei   { SELECT tableoid::regclass, * FROM wl_i ORDER BY id, k, v; }
step seet   { SELECT * FROM wl_t ORDER BY id, k, v; }
step seep   { SELECT * FROM wl_p ORDER BY id, k, v; }

permutation b1 touch left c1 seet
permutation b1 out left c1 seet
permutation b1 rekey left c1 seet
permutation b1 touch gone new left c1 seet
permutation b1 touch amove left c1 seet
permutation b1 touch gone new leftp c1 seep
permutation b1 out leftp c1 seep
permutation b1 touch gone new lnull c1 seet
permutation b1 out lnull c1 seet
permutation b1 touch new lnullp c1 seep
permutation b1 touch new anti c1 seet
permutation b1 rekey anti c1 seet
permutation b1 touch new notin c1 seep
permutation b1 out notin c1 seep
permutation b1 touch later c1 seet
permutation b1 out later c1 seet

# the target hashed past the outer join
permutation jcl xpast b1 touch past c1 seet
permutation jcl b1 out past c1 seet
permutation jcl b1 rekey past c1 seet
permutation jcl b1 del past c1 seet
permutation jcl b1 touch new gone past c1 seet
permutation jcl xpastn b1 touch new pastn c1 seet
permutation jcl b1 rekey pastn c1 seet
permutation jcl b1 del pastn c1 seet
# the matches in a partitioned table
permutation b1 touch xpgone xpart c1 seet
permutation b1 rekey xpart c1 seet
# a NULL in the set, or one the statement does not see
permutation b1 touch innull c1 seet
permutation b1 touch inull inlate c1 seet
# several children, a matched row no longer one after the wait
permutation b1 itouch mrg c1 seei
permutation b1 irekey mrg c1 seei
permutation b1 idel mrg c1 seei
