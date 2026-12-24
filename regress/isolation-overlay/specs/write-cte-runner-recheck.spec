# A data-modifying CTE's UPDATE or DELETE over a join whose recheck the runner makes: the row goes on into the CTE's store
# once, in its place, with the newest version's columns (a long one too), a row that no longer passes does not, and the
# CTEs the write reads are read as they stand, never run again.

setup
{
  CREATE TABLE cw_t (id int, k int, v int, s text);
  ALTER TABLE cw_t ALTER s SET STORAGE EXTERNAL;
  CREATE TABLE cw_x (id int, v int);
  CREATE TABLE cw_p (id int, k int, v int) PARTITION BY RANGE (id);
  CREATE TABLE cw_p0 PARTITION OF cw_p FOR VALUES FROM (MINVALUE) TO (4);
  CREATE TABLE cw_p1 PARTITION OF cw_p DEFAULT;
  CREATE SEQUENCE cw_seq;
  INSERT INTO cw_t SELECT g, g % 3, g, repeat(chr(64 + g), 3000) FROM generate_series(1, 12) g;
  INSERT INTO cw_x SELECT g, g * 100 FROM generate_series(1, 200) g;
  INSERT INTO cw_p SELECT id, k, v FROM cw_t;
  ANALYZE cw_t; ANALYZE cw_x; ANALYZE cw_p;
}

teardown { DROP TABLE cw_t, cw_x, cw_p; DROP SEQUENCE cw_seq; }

session s1
step b1     { BEGIN; }
step touch  { UPDATE cw_t SET v = v + 1000, s = repeat('z', 5000) WHERE id IN (3, 4, 6); }
step out    { UPDATE cw_t SET k = 9 WHERE id IN (3, 4); }
step rekey  { UPDATE cw_t SET id = id + 1 WHERE id IN (3, 4); }
step del    { DELETE FROM cw_t WHERE id IN (3, 4); }
step ptouch { UPDATE cw_p SET v = v + 1000 WHERE id IN (3, 4, 6); }
step pout   { UPDATE cw_p SET k = 9 WHERE id IN (3, 4); }
step c1     { COMMIT; }
step rb1    { ROLLBACK; }

session s2
setup       { SET enable_mergejoin = off; SET enable_nestloop = off; }
step upd    { WITH w AS (UPDATE cw_t t SET v = t.v + x.v FROM cw_x x WHERE x.id = t.id AND t.k < 3 RETURNING t.id, t.v, x.v AS xv, left(t.s, 3) || length(t.s) AS s) SELECT * FROM w; }
step updt   { WITH w AS (UPDATE cw_t t SET v = t.v + x.v FROM cw_x x WHERE x.id = t.id AND t.k < 3 RETURNING t.id, t.v, t.s) SELECT id, v, length(s), md5(s) FROM w ORDER BY id, v; }
step oldnew { WITH w AS (UPDATE cw_t t SET v = t.v + x.v FROM cw_x x WHERE x.id = t.id AND t.k < 3 RETURNING t.id, old.v AS o, new.v AS n, t.tableoid::regclass) SELECT * FROM w; }
step del2   { WITH w AS (DELETE FROM cw_t t USING cw_x x WHERE x.id = t.id AND t.k < 3 RETURNING t.id, t.v, x.v AS xv) SELECT count(*), sum(v), sum(xv) FROM w; }
step src    { WITH src AS MATERIALIZED (SELECT id, v, nextval('cw_seq') AS n FROM cw_x WHERE id < 20), w AS (UPDATE cw_t t SET v = t.v + src.v FROM src WHERE src.id = t.id AND t.k < 3 RETURNING t.id, t.v, src.n) SELECT * FROM w; }
step twice  { WITH w AS (UPDATE cw_t t SET v = t.v + x.v FROM cw_x x WHERE x.id = t.id AND t.k < 3 RETURNING t.id, t.v) SELECT a.id, a.v, b.v FROM w a JOIN w b USING (id) ORDER BY id, a.v; }
step unread { WITH w AS (UPDATE cw_t t SET v = t.v + x.v FROM cw_x x WHERE x.id = t.id AND t.k < 3 RETURNING t.id) SELECT 1 AS one; }
step part   { WITH w AS (UPDATE cw_p t SET v = t.v + x.v FROM cw_x x WHERE x.id = t.id AND t.k < 3 RETURNING t.tableoid::regclass, t.id, t.v, x.v AS xv) SELECT * FROM w ORDER BY id; }
step partd  { WITH w AS (DELETE FROM cw_p t USING cw_x x WHERE x.id = t.id AND t.k < 3 RETURNING t.id, t.v) SELECT count(*), sum(v), sum(id) FROM w; }
step seep   { SELECT tableoid::regclass, * FROM cw_p ORDER BY id, v; }
step fail   { WITH w AS (UPDATE cw_t t SET v = 1 / (t.v - 1004) FROM cw_x x WHERE x.id = t.id AND t.k < 3 RETURNING t.id, t.s) SELECT count(*) FROM w; }
step seq    { SELECT last_value FROM cw_seq; }
step see    { SELECT id, k, v, length(s) FROM cw_t ORDER BY id, k, v; }

permutation b1 touch upd c1 see
permutation b1 out upd c1 see
permutation b1 rekey upd c1 see
permutation b1 del upd c1 see
permutation b1 touch upd rb1 see
permutation b1 touch updt c1 see
permutation b1 touch oldnew c1 see
permutation b1 touch del2 c1 see
permutation b1 out del2 c1 see
permutation b1 touch src c1 seq see
permutation b1 out src c1 seq see
permutation b1 touch twice c1 see
permutation b1 touch unread c1 see
permutation b1 out unread c1 see
permutation b1 touch fail c1 see
permutation b1 ptouch part c1 seep
permutation b1 pout part c1 seep
permutation b1 ptouch partd c1 seep
