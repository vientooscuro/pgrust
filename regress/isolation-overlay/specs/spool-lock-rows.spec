# A row lock whose locked relation is read through a Materialize, one of its rows
# updated by another transaction meanwhile: after the recheck of that row the
# rows read next are locked at their own addresses. They were locked at the page
# the updated row had moved to: another row there (old), or "corrupt line
# pointer" where the page was new (new). free lists the rows left locked.

setup
{
  CREATE TABLE slr_old (id int PRIMARY KEY, t text, p text);
  CREATE TABLE slr_new (id int PRIMARY KEY, t text, p text);
  CREATE TABLE slr_b (k int, v int, p text);
  INSERT INTO slr_old SELECT g, '', repeat('z', 90) FROM generate_series(1, 230) g;
  INSERT INTO slr_new SELECT g, '', repeat('z', 90) FROM generate_series(1, 195) g;
  INSERT INTO slr_b SELECT g % 100, g, repeat('x', 300) FROM generate_series(1, 3000) g;
}
setup { VACUUM ANALYZE slr_old; }
setup { VACUUM ANALYZE slr_new; }
setup { VACUUM ANALYZE slr_b; }

teardown { DROP TABLE slr_old, slr_new, slr_b; }

session s1
step b1     { BEGIN; }
step told   { UPDATE slr_old SET t = 'touched' WHERE id = 2; }
step tnew   { UPDATE slr_new SET t = 'touched' WHERE id = 2; }
step c1     { COMMIT; }
step pages  { SELECT (SELECT ctid FROM slr_old WHERE id = 2) AS old, (SELECT max(ctid) FROM slr_old WHERE id <> 2) AS last_old, (SELECT ctid FROM slr_new WHERE id = 2) AS new, (SELECT max(ctid) FROM slr_new WHERE id <> 2) AS last_new; }

session s2
step b2     { BEGIN; SET LOCAL enable_hashjoin = off; SET LOCAL enable_mergejoin = off; SET LOCAL enable_indexscan = off; SET LOCAL enable_bitmapscan = off; }
step old    { SELECT a.id, a.t, y.v FROM slr_old a CROSS JOIN (SELECT v FROM slr_b b WHERE v = 2 OFFSET 0) y WHERE a.id < 6 FOR UPDATE OF a; }
step new    { SELECT a.id, a.t, y.v FROM slr_new a CROSS JOIN (SELECT v FROM slr_b b WHERE v = 2 OFFSET 0) y WHERE a.id < 6 FOR UPDATE OF a; }
step several { SELECT a.id, a.t, y.v FROM slr_new a CROSS JOIN (SELECT v FROM slr_b b WHERE v % 1000 = 2 OFFSET 0) y WHERE a.id < 4 FOR UPDATE OF a; }
step plain  { SELECT a.id, a.t, b.v FROM slr_old a JOIN slr_b b ON b.v > a.id - 50 WHERE a.id < 6 AND b.v % 3000 = 2 FOR UPDATE OF a; }
step both   { SELECT a.id, a.t, b.v FROM slr_old a JOIN slr_b b ON b.v > a.id - 50 WHERE a.id < 6 AND b.v % 3000 = 2 FOR UPDATE; }
step c2     { COMMIT; }

session s3
step freeold { SELECT array_agg(id ORDER BY id) AS locked FROM slr_old WHERE id NOT IN (SELECT id FROM (SELECT id FROM slr_old FOR UPDATE SKIP LOCKED) f); }
step freenew { SELECT array_agg(id ORDER BY id) AS locked FROM slr_new WHERE id NOT IN (SELECT id FROM (SELECT id FROM slr_new FOR UPDATE SKIP LOCKED) f); }

permutation b2 old freeold c2
permutation b1 told b2 old c1 freeold c2
permutation b1 tnew b2 new c1 freenew c2
permutation b1 tnew b2 several c1 freenew c2
permutation b1 told b2 plain c1 freeold c2
permutation b1 told b2 both c1 freeold c2
permutation b1 told tnew c1 pages
