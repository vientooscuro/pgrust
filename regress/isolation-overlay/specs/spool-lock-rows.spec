# A row lock whose locked relation is read through a Materialize, one of its rows
# updated by another transaction meanwhile: after the recheck of that row the
# rows read next are locked at their own addresses. They were locked at the page
# the updated row had moved to: another row there (old), or "corrupt line
# pointer" where the page was new (new). free lists the rows left locked. Beside
# them: the other relation locked or written while the spooled one is only read
# (ofb, upd), its row null-extended (nullb), SKIP LOCKED and NOWAIT, and a merge
# join of two index scans (merge). shape gives each plan's nodes: the locked
# relation, or the read one, below a Materialize.

setup
{
  CREATE TABLE slr_old (id int PRIMARY KEY, t text, p text);
  CREATE TABLE slr_new (id int PRIMARY KEY, t text, p text);
  CREATE TABLE slr_b (k int, v int, p text);
  INSERT INTO slr_old SELECT g, '', repeat('z', 90) FROM generate_series(1, 230) g;
  INSERT INTO slr_new SELECT g, '', repeat('z', 90) FROM generate_series(1, 195) g;
  INSERT INTO slr_b SELECT g % 100, g, repeat('x', 300) FROM generate_series(1, 3000) g;
  CREATE UNIQUE INDEX slr_b_v ON slr_b (v);
  CREATE FUNCTION slr_shape(q text) RETURNS text LANGUAGE plpgsql AS $$
    DECLARE l record; s text; p text := '';
    BEGIN
      FOR l IN EXECUTE 'EXPLAIN (COSTS OFF) ' || q LOOP
        s := substring(l."QUERY PLAN" from '^ *(?:->  )?([A-Z][A-Za-z ]*?)(?: on .*| using .*)?$');
        IF s IS NOT NULL THEN p := p || ' / ' || s; END IF;
      END LOOP;
      RETURN substring(p from 4);
    END $$;
}
setup { VACUUM ANALYZE slr_old; }
setup { VACUUM ANALYZE slr_new; }
setup { VACUUM ANALYZE slr_b; }

teardown { DROP FUNCTION slr_shape; DROP TABLE slr_old, slr_new, slr_b; }

session s1
step b1     { BEGIN; }
step told   { UPDATE slr_old SET t = 'touched' WHERE id = 2; }
step tnew   { UPDATE slr_new SET t = 'touched' WHERE id = 2; }
step tb     { UPDATE slr_b SET k = k + 1000 WHERE v IN (2, 1002); }
step c1     { COMMIT; }
step pages  { SELECT (SELECT ctid FROM slr_old WHERE id = 2) AS old, (SELECT max(ctid) FROM slr_old WHERE id <> 2) AS last_old, (SELECT ctid FROM slr_new WHERE id = 2) AS new, (SELECT max(ctid) FROM slr_new WHERE id <> 2) AS last_new; }

session s2
step b2     { BEGIN; SET LOCAL enable_hashjoin = off; SET LOCAL enable_mergejoin = off; SET LOCAL enable_indexscan = off; SET LOCAL enable_bitmapscan = off; }
step old    { SELECT a.id, a.t, y.v FROM slr_old a CROSS JOIN (SELECT v FROM slr_b b WHERE v % 3000 = 2 OFFSET 0) y WHERE a.id < 6 FOR UPDATE OF a; }
step new    { SELECT a.id, a.t, y.v FROM slr_new a CROSS JOIN (SELECT v FROM slr_b b WHERE v % 3000 = 2 OFFSET 0) y WHERE a.id < 6 FOR UPDATE OF a; }
step several { SELECT a.id, a.t, y.v FROM slr_new a CROSS JOIN (SELECT v FROM slr_b b WHERE v % 1000 = 2 OFFSET 0) y WHERE a.id < 4 FOR UPDATE OF a; }
step plain  { SELECT a.id, a.t, b.v FROM slr_old a JOIN slr_b b ON b.v > a.id - 50 WHERE a.id < 6 AND b.v % 3000 = 2 FOR UPDATE OF a; }
step both   { SELECT a.id, a.t, b.v FROM slr_old a JOIN slr_b b ON b.v > a.id - 50 WHERE a.id < 6 AND b.v % 3000 = 2 FOR UPDATE; }
step bi     { BEGIN; SET LOCAL enable_hashjoin = off; SET LOCAL enable_nestloop = off; SET LOCAL enable_seqscan = off; SET LOCAL enable_sort = off; SET LOCAL enable_bitmapscan = off; }
step ofb    { SELECT a.id, b.v, b.k FROM slr_old a JOIN slr_b b ON b.v > a.id - 500 WHERE a.id < 4 AND b.v % 1000 = 2 FOR UPDATE OF b; }
step upd    { UPDATE slr_b b SET p = 'u' || a.id FROM slr_old a WHERE b.v > a.id - 500 AND a.id % 130 = 5 AND b.v % 1000 = 2 RETURNING b.v, b.k, a.id > 0 AS read; }
step nullb  { SELECT a.id, b.v, b.k FROM slr_b b LEFT JOIN slr_old a ON a.id > b.v - 1500 AND a.id < 3 WHERE b.v % 1000 = 2 FOR UPDATE OF b; }
step skip   { SELECT a.id, a.t, b.v FROM slr_old a JOIN slr_b b ON b.v > a.id - 50 WHERE a.id < 6 AND b.v % 3000 = 2 FOR UPDATE OF a SKIP LOCKED; }
step nowait { SELECT a.id, a.t, b.v FROM slr_old a JOIN slr_b b ON b.v > a.id - 50 WHERE a.id < 6 AND b.v % 3000 = 2 FOR UPDATE OF a NOWAIT; }
step merge  { SELECT a.id, a.t, b.v FROM slr_old a JOIN slr_b b ON b.v = a.id WHERE a.id % 65 < 4 FOR UPDATE; }
step xold     { SELECT slr_shape($q$SELECT a.id, a.t, y.v FROM slr_old a CROSS JOIN (SELECT v FROM slr_b b WHERE v % 3000 = 2 OFFSET 0) y WHERE a.id < 6 FOR UPDATE OF a$q$); }
step xnew     { SELECT slr_shape($q$SELECT a.id, a.t, y.v FROM slr_new a CROSS JOIN (SELECT v FROM slr_b b WHERE v % 3000 = 2 OFFSET 0) y WHERE a.id < 6 FOR UPDATE OF a$q$); }
step xseveral { SELECT slr_shape($q$SELECT a.id, a.t, y.v FROM slr_new a CROSS JOIN (SELECT v FROM slr_b b WHERE v % 1000 = 2 OFFSET 0) y WHERE a.id < 4 FOR UPDATE OF a$q$); }
step xplain   { SELECT slr_shape($q$SELECT a.id, a.t, b.v FROM slr_old a JOIN slr_b b ON b.v > a.id - 50 WHERE a.id < 6 AND b.v % 3000 = 2 FOR UPDATE OF a$q$); }
step xboth    { SELECT slr_shape($q$SELECT a.id, a.t, b.v FROM slr_old a JOIN slr_b b ON b.v > a.id - 50 WHERE a.id < 6 AND b.v % 3000 = 2 FOR UPDATE$q$); }
step xofb     { SELECT slr_shape($q$SELECT a.id, b.v, b.k FROM slr_old a JOIN slr_b b ON b.v > a.id - 500 WHERE a.id < 4 AND b.v % 1000 = 2 FOR UPDATE OF b$q$); }
step xupd     { SELECT slr_shape($q$UPDATE slr_b b SET p = 'u' || a.id FROM slr_old a WHERE b.v > a.id - 500 AND a.id % 130 = 5 AND b.v % 1000 = 2 RETURNING b.v, b.k, a.id > 0 AS read$q$); }
step xnullb   { SELECT slr_shape($q$SELECT a.id, b.v, b.k FROM slr_b b LEFT JOIN slr_old a ON a.id > b.v - 1500 AND a.id < 3 WHERE b.v % 1000 = 2 FOR UPDATE OF b$q$); }
step xmerge   { SELECT slr_shape($q$SELECT a.id, a.t, b.v FROM slr_old a JOIN slr_b b ON b.v = a.id WHERE a.id % 65 < 4 FOR UPDATE$q$); }
step c2     { COMMIT; }

session s3
step freeold { SELECT array_agg(id ORDER BY id) AS locked FROM slr_old WHERE id NOT IN (SELECT id FROM (SELECT id FROM slr_old FOR UPDATE SKIP LOCKED) f); }
step freenew { SELECT array_agg(id ORDER BY id) AS locked FROM slr_new WHERE id NOT IN (SELECT id FROM (SELECT id FROM slr_new FOR UPDATE SKIP LOCKED) f); }
step freeb   { SELECT array_agg(v ORDER BY v) AS locked FROM slr_b WHERE v NOT IN (SELECT v FROM (SELECT v FROM slr_b FOR UPDATE SKIP LOCKED) f); }

permutation b2 xold xnew xseveral xplain xboth xofb xupd xnullb c2
permutation bi xmerge c2
permutation b2 old freeold c2
permutation b1 told b2 old c1 freeold c2
permutation b1 tnew b2 new c1 freenew c2
permutation b1 tnew b2 several c1 freenew c2
permutation b1 told b2 plain c1 freeold c2
permutation b1 told b2 both c1 freeold c2
permutation b1 told tnew c1 pages
permutation b1 tb b2 ofb c1 freeb freeold c2
permutation b1 tb b2 upd c1 freeb c2
permutation b1 tb b2 nullb c1 freeb c2
permutation b1 told b2 skip freeold c1 c2
permutation b1 told b2 nowait c1 c2
permutation b1 told bi merge c1 freeold freeb c2
