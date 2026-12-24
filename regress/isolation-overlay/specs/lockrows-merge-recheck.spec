# A row lock or a write over a merge join, both sides pulled from their indexes. The
# recheck runs the join once over the locked row's newest version and must leave
# the statement's own scans where they stopped: every later row still joins.

setup
{
  CREATE TABLE mrg_a (id int PRIMARY KEY, v int);
  CREATE TABLE mrg_b (id int PRIMARY KEY, lim int);
  CREATE TABLE mrg_d (id int, k int, PRIMARY KEY (id, k));
  INSERT INTO mrg_a SELECT g, g FROM generate_series(1, 200) g;
  INSERT INTO mrg_b SELECT g, 1000 FROM generate_series(1, 200) g;
  INSERT INTO mrg_d SELECT g, k FROM generate_series(1, 60) g, generate_series(1, 3) k WHERE g % 7 <> 0;
}
setup { VACUUM ANALYZE mrg_a; }
setup { VACUUM ANALYZE mrg_b; }
setup { VACUUM ANALYZE mrg_d; }

teardown { DROP TABLE mrg_a, mrg_b, mrg_d; }

session s1
step b1     { BEGIN; }
step out5   { UPDATE mrg_a SET v = 1000000 WHERE id = 5; }
step touch5 { UPDATE mrg_a SET v = v WHERE id = 5; }
step two    { UPDATE mrg_a SET v = 1000000 WHERE id IN (5, 100); }
step b5     { UPDATE mrg_b SET lim = 0 WHERE id = 5; }
step nob5   { DELETE FROM mrg_b WHERE id = 5; }
step low    { UPDATE mrg_a SET v = 1000000 WHERE id IN (2, 4); }
step hold5  { SELECT id FROM mrg_a WHERE id = 5 FOR UPDATE; }
step c1     { COMMIT; }

session s2
setup       { SET enable_hashjoin = off; SET enable_nestloop = off; SET enable_sort = off; }
step b2     { BEGIN; }
step x      { EXPLAIN (COSTS OFF) SELECT a.id FROM mrg_a a JOIN mrg_b b ON a.id = b.id AND a.v < b.lim FOR UPDATE; }
step both   { SELECT a.id, b.lim FROM mrg_a a JOIN mrg_b b ON a.id = b.id AND a.v < b.lim FOR UPDATE; }
step lim    { SELECT a.id, b.lim FROM mrg_a a JOIN mrg_b b ON a.id = b.id AND a.v < b.lim ORDER BY a.id LIMIT 20 FOR UPDATE OF a; }
step inner  { SELECT a.id, b.lim FROM mrg_a a JOIN mrg_b b ON a.id = b.id AND a.v < b.lim FOR UPDATE OF a; }
step left   { SELECT a.id, b.lim FROM mrg_a a LEFT JOIN mrg_b b ON a.id = b.id AND a.v < b.lim FOR UPDATE OF a; }
step dup    { SELECT a.id, d.k FROM mrg_a a JOIN mrg_d d ON a.id = d.id AND a.v < 1000 FOR UPDATE OF a; }
step dupl   { SELECT a.id, d.k FROM mrg_a a LEFT JOIN mrg_d d ON a.id = d.id AND a.v < 1000 WHERE a.id < 20 FOR UPDATE OF a; }
step off    { SELECT a.id, b.lim FROM mrg_a a JOIN mrg_b b ON a.id = b.id AND a.v < b.lim ORDER BY a.id LIMIT 6 OFFSET 3 FOR UPDATE OF a; }
step offl   { SELECT a.id, b.lim FROM mrg_a a LEFT JOIN mrg_b b ON a.id = b.id AND a.v < b.lim ORDER BY a.id LIMIT 6 OFFSET 3 FOR UPDATE OF a; }
step offb   { SELECT a.id, b.lim FROM mrg_a a JOIN mrg_b b ON a.id = b.id AND a.v < b.lim ORDER BY a.id LIMIT 6 OFFSET 3 FOR UPDATE; }
step skip   { SELECT a.id, b.lim FROM mrg_a a JOIN mrg_b b ON a.id = b.id AND a.v < b.lim ORDER BY a.id LIMIT 6 FOR UPDATE OF a SKIP LOCKED; }
step ser2   { BEGIN ISOLATION LEVEL SERIALIZABLE; }
step upd    { WITH u AS (UPDATE mrg_a a SET v = a.v + 1 FROM mrg_b b WHERE a.id = b.id AND a.v < b.lim RETURNING a.id) SELECT count(*), sum(id) FROM u; }
step updt   { UPDATE mrg_a a SET v = a.v + 5000 FROM mrg_b b WHERE a.id = b.id AND a.v < b.lim; }
step del    { DELETE FROM mrg_a a USING mrg_b b WHERE a.id = b.id AND a.v < b.lim; }
step mrg    { MERGE INTO mrg_a a USING mrg_b b ON a.id = b.id AND a.v < b.lim WHEN MATCHED THEN UPDATE SET v = a.v + 5000; }
step cnt    { SELECT count(*), count(*) FILTER (WHERE v BETWEEN 5000 AND 9999) AS raised FROM mrg_a; }
step c2     { COMMIT; }

session s3
step free   { SELECT id FROM mrg_a WHERE id < 16 ORDER BY id FOR UPDATE SKIP LOCKED; }

permutation x b1 out5 b2 both c1 c2
permutation b1 touch5 b2 both c1 c2
permutation b1 two b2 both c1 c2
permutation b1 nob5 b2 both c1 c2
permutation b1 b5 b2 both c1 c2
permutation b1 out5 b2 lim c1 c2
permutation b1 touch5 b2 lim c1 c2
permutation b1 out5 b2 inner c1 c2
permutation b1 touch5 b2 inner c1 c2
permutation b1 two b2 inner c1 c2
permutation b1 out5 b2 left c1 c2
permutation b1 nob5 out5 b2 left c1 c2
permutation b1 two b2 left c1 c2
# an inner with several rows a key, and with keys missing
permutation b1 out5 b2 dup c1 c2
permutation b1 touch5 b2 dup c1 c2
permutation b1 out5 b2 dupl c1 c2
permutation b1 touch5 b2 dupl c1 c2
# under a LIMIT / OFFSET
permutation b1 low b2 off c1 free c2
permutation b1 out5 b2 off c1 free c2
permutation b1 low b2 offl c1 free c2
permutation b1 low b2 offb c1 free c2
permutation b1 b5 b2 offb c1 free c2
permutation b1 hold5 b2 skip free c1 c2
permutation b1 out5 ser2 off c1 c2
# writes: every row the merge reaches after the recheck is still written
permutation b1 out5 b2 upd c1 c2
permutation b1 out5 b2 updt c1 cnt c2
permutation b1 touch5 b2 updt c1 cnt c2
permutation b1 out5 b2 del c1 cnt c2
permutation b1 out5 b2 mrg c1 cnt c2
