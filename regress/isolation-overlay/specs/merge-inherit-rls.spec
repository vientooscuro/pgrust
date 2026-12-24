# MERGE ... WHEN NOT MATCHED THEN INSERT into an inheritance root under a row-level security WITH CHECK: the root's row is
# checked once, by the policy as the root has it. The children, of another column order or other types, bring lists of
# their own, in their own column numbers, which are not the root's.

setup
{
  CREATE ROLE mir_u;
  CREATE TABLE mir_s (a int, t text);
  INSERT INTO mir_s VALUES (1, 'aa'), (2, 'bb'), (50, 'ok'), (60, 'ok');
  CREATE TABLE mir_p (a int, t text);
  CREATE TABLE mir_c (t text, a int);
  ALTER TABLE mir_c INHERIT mir_p;
  CREATE TABLE mir_q (a int, t text);
  CREATE TABLE mir_d (z numeric, y bigint, t text, x text, a int);
  ALTER TABLE mir_d INHERIT mir_q;
  CREATE TABLE mir_e (gone int, a int, t text);
  ALTER TABLE mir_e DROP gone;
  ALTER TABLE mir_e INHERIT mir_q;
  INSERT INTO mir_p VALUES (1, 'zz');
  INSERT INTO mir_c (a, t) VALUES (2, 'zz');
  INSERT INTO mir_q VALUES (1, 'zz');
  INSERT INTO mir_d (a, t) VALUES (2, 'zz');
  ALTER TABLE mir_p ENABLE ROW LEVEL SECURITY; ALTER TABLE mir_p FORCE ROW LEVEL SECURITY;
  ALTER TABLE mir_q ENABLE ROW LEVEL SECURITY; ALTER TABLE mir_q FORCE ROW LEVEL SECURITY;
  CREATE POLICY mir_r ON mir_p USING (true) WITH CHECK (a < 55 AND length(t) = 2);
  CREATE POLICY mir_r ON mir_q USING (true) WITH CHECK (a < 55 AND length(t) = 2);
  GRANT ALL ON mir_s, mir_p, mir_c, mir_q, mir_d, mir_e TO mir_u;
}

teardown { DROP TABLE mir_s, mir_p, mir_c, mir_q, mir_d, mir_e; DROP ROLE mir_u; }

session s1
setup       { SET ROLE mir_u; }
step passp  { MERGE INTO mir_p p USING (SELECT * FROM mir_s WHERE a < 55) s ON p.a = s.a WHEN NOT MATCHED THEN INSERT (a, t) VALUES (s.a, s.t); }
step failp  { MERGE INTO mir_p p USING mir_s s ON p.a = s.a WHEN NOT MATCHED THEN INSERT (a, t) VALUES (s.a, s.t); }
step retp   { MERGE INTO mir_p p USING (SELECT * FROM mir_s WHERE a < 55) s ON p.a = s.a WHEN NOT MATCHED THEN INSERT (a, t) VALUES (s.a, s.t) RETURNING merge_action(), p.a, p.t, p.tableoid::regclass; }
step passq  { MERGE INTO mir_q p USING (SELECT * FROM mir_s WHERE a < 55) s ON p.a = s.a WHEN NOT MATCHED THEN INSERT (a, t) VALUES (s.a, s.t); }
step failq  { MERGE INTO mir_q p USING mir_s s ON p.a = s.a WHEN NOT MATCHED THEN INSERT (a, t) VALUES (s.a, s.t); }
step seep   { SELECT tableoid::regclass, a, t FROM mir_p ORDER BY a, t; }
step seeq   { SELECT tableoid::regclass, a, t FROM mir_q ORDER BY a, t; }
teardown    { RESET ROLE; }

permutation passp seep
permutation failp seep
permutation retp seep
permutation passq seeq
permutation failq seeq
