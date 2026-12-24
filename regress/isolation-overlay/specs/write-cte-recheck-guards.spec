# A data-modifying CTE's row rechecked by the runner under what guards a write: BEFORE and AFTER triggers, row security
# with WITH CHECK, a view's CHECK OPTION, and a new version that belongs in another partition.

setup
{
  CREATE TABLE cg_t (id int, k int, v int);
  CREATE TABLE cg_x (id int, v int);
  CREATE TABLE cg_log (n serial, what text);
  CREATE TABLE cg_r (id int, k int, v int);
  CREATE TABLE cg_p (id int, k int, v int) PARTITION BY RANGE (v);
  CREATE TABLE cg_p0 PARTITION OF cg_p FOR VALUES FROM (MINVALUE) TO (1000);
  CREATE TABLE cg_p1 PARTITION OF cg_p DEFAULT;
  INSERT INTO cg_t SELECT g, g % 3, g FROM generate_series(1, 12) g;
  INSERT INTO cg_x SELECT g, g * 100 FROM generate_series(1, 200) g;
  INSERT INTO cg_r SELECT * FROM cg_t;
  INSERT INTO cg_p SELECT * FROM cg_t;
  CREATE FUNCTION cg_bef() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN
    INSERT INTO cg_log (what) VALUES (tg_op || ' before ' || old.v);
    IF tg_op = 'DELETE' THEN RETURN old; END IF;
    IF old.v = 1004 THEN RETURN NULL; END IF;
    new.v := new.v + 1; RETURN new; END $$;
  CREATE FUNCTION cg_aft() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN
    INSERT INTO cg_log (what) VALUES (tg_op || ' after ' || old.v || coalesce(' ' || new.v, '')); RETURN NULL; END $$;
  CREATE TRIGGER b BEFORE UPDATE OR DELETE ON cg_t FOR EACH ROW EXECUTE FUNCTION cg_bef();
  CREATE TRIGGER a AFTER UPDATE OR DELETE ON cg_t FOR EACH ROW EXECUTE FUNCTION cg_aft();
  CREATE VIEW cg_v AS SELECT * FROM cg_r WHERE v < 1500 WITH CHECK OPTION;
  CREATE ROLE regress_cg_user;
  GRANT ALL ON cg_r, cg_x, cg_v TO regress_cg_user;
  ALTER TABLE cg_r ENABLE ROW LEVEL SECURITY;
  CREATE POLICY p ON cg_r TO regress_cg_user USING (k < 3) WITH CHECK (v < 1350);
  ANALYZE cg_t; ANALYZE cg_x; ANALYZE cg_r; ANALYZE cg_p;
}

teardown
{
  DROP VIEW cg_v; DROP TABLE cg_t, cg_x, cg_log, cg_r, cg_p; DROP FUNCTION cg_bef, cg_aft; DROP ROLE regress_cg_user;
}

session s1
step b1     { BEGIN; }
step touch  { UPDATE cg_t SET v = v + 1000 WHERE id IN (3, 4, 6); }
step rtouch { UPDATE cg_r SET v = v + 1000 WHERE id = 3; }
step rfar   { UPDATE cg_r SET v = v + 1000 WHERE id IN (3, 4); }
step rhide  { UPDATE cg_r SET k = 9 WHERE id IN (3, 4); }
step ptouch { UPDATE cg_p SET k = k + 10 WHERE id IN (3, 4, 6); }
step phigh  { UPDATE cg_p SET v = v + 500 WHERE id IN (3, 4, 6); }
step pmoved { UPDATE cg_p SET v = v + 5000 WHERE id = 4; }
step c1     { COMMIT; }

session s2
setup       { SET enable_mergejoin = off; SET enable_nestloop = off; }
step user   { SET ROLE regress_cg_user; }
step upd    { WITH w AS (UPDATE cg_t t SET v = t.v + x.v FROM cg_x x WHERE x.id = t.id AND t.k < 3 RETURNING t.id, old.v AS o, t.v) SELECT * FROM w; }
step del    { WITH w AS (DELETE FROM cg_t t USING cg_x x WHERE x.id = t.id AND t.k < 3 RETURNING t.id, t.v) SELECT count(*), sum(v) FROM w; }
step rupd   { WITH w AS (UPDATE cg_r t SET v = t.v + x.v FROM cg_x x WHERE x.id = t.id AND t.id < 5 RETURNING t.id, t.v) SELECT * FROM w; }
step vupd   { WITH w AS (UPDATE cg_v t SET v = t.v + x.v * 2 FROM cg_x x WHERE x.id = t.id AND t.id < 5 RETURNING t.id, t.v) SELECT * FROM w; }
step pupd   { WITH w AS (UPDATE cg_p t SET v = t.v + x.v FROM cg_x x WHERE x.id = t.id AND t.id < 8 RETURNING t.tableoid::regclass, t.id, t.k, t.v) SELECT * FROM w ORDER BY id; }
step reset  { RESET ROLE; }
step log    { SELECT what FROM cg_log ORDER BY n; }
step see    { SELECT * FROM cg_t ORDER BY id; }
step rsee   { SELECT * FROM cg_r WHERE id < 6 ORDER BY id; }
step psee   { SELECT tableoid::regclass, * FROM cg_p WHERE id < 8 ORDER BY id; }

permutation b1 touch upd c1 log see
permutation b1 touch del c1 log see
permutation user b1 rtouch rupd c1 reset rsee
permutation user b1 rfar rupd c1 reset rsee
permutation user b1 rhide rupd c1 reset rsee
permutation b1 rtouch vupd c1 rsee
permutation b1 rfar vupd c1 rsee
permutation b1 ptouch pupd c1 psee
permutation b1 phigh pupd c1 psee
permutation b1 pmoved pupd c1 psee
