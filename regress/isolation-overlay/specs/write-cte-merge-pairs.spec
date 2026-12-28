# Two data-modifying CTEs writing one table, a MERGE beside a MERGE or an INSERT, with row and statement triggers and a
# foreign key: each fires its own commands' triggers, in PostgreSQL's order. Two ModifyTables of one table whose statement
# triggers differ are refused (0A000) in steps mread, munread, minsert, insertm, fk, leaf and main, which PostgreSQL 19
# answers with the triggers of each ModifyTable fired at its own start and end.

setup
{
  CREATE TABLE mk (id int PRIMARY KEY);
  INSERT INTO mk VALUES (1), (2);
  CREATE TABLE mg (id int, k int CONSTRAINT mg_k REFERENCES mk, v int) PARTITION BY RANGE (id);
  CREATE TABLE mg0 PARTITION OF mg FOR VALUES FROM (0) TO (100);
  INSERT INTO mg VALUES (1, 1, 1), (2, 1, 2);
  CREATE TABLE mm (id int PRIMARY KEY, k int CONSTRAINT mm_k REFERENCES mk, v int);
  INSERT INTO mm VALUES (1, 1, 1), (2, 1, 2), (3, 1, 3);
  CREATE TABLE ms (id int, v int);
  INSERT INTO ms VALUES (1, 10), (5, 50);
  CREATE FUNCTION mm_note() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN RAISE NOTICE '% % % %', tg_when, tg_level, tg_op, CASE WHEN tg_level = 'ROW' THEN coalesce(new.id, old.id) END; IF tg_op = 'DELETE' THEN RETURN old; END IF; RETURN new; END $$;
  CREATE TRIGGER rb BEFORE INSERT OR UPDATE OR DELETE ON mm FOR EACH ROW EXECUTE FUNCTION mm_note();
  CREATE TRIGGER ra AFTER INSERT OR UPDATE OR DELETE ON mm FOR EACH ROW EXECUTE FUNCTION mm_note();
  CREATE TRIGGER sb BEFORE INSERT OR UPDATE OR DELETE ON mm FOR EACH STATEMENT EXECUTE FUNCTION mm_note();
  CREATE TRIGGER sa AFTER INSERT OR UPDATE OR DELETE ON mm FOR EACH STATEMENT EXECUTE FUNCTION mm_note();
  CREATE TRIGGER sb BEFORE INSERT OR UPDATE OR DELETE ON mg FOR EACH STATEMENT EXECUTE FUNCTION mm_note();
  CREATE TRIGGER sb BEFORE INSERT OR UPDATE OR DELETE ON mg0 FOR EACH STATEMENT EXECUTE FUNCTION mm_note();
  CREATE TABLE mr (id int PRIMARY KEY, k int CONSTRAINT mr_k REFERENCES mk, v int);
  INSERT INTO mr VALUES (1, 1, 1), (2, 1, 2), (3, 1, 3);
  CREATE TRIGGER rb BEFORE INSERT OR UPDATE OR DELETE ON mr FOR EACH ROW EXECUTE FUNCTION mm_note();
  CREATE TRIGGER ra AFTER INSERT OR UPDATE OR DELETE ON mr FOR EACH ROW EXECUTE FUNCTION mm_note();
  CREATE TABLE mq (id int, k int, v int) PARTITION BY RANGE (id);
  CREATE TABLE mq0 PARTITION OF mq FOR VALUES FROM (0) TO (100);
  INSERT INTO mq VALUES (1, 1, 1), (2, 1, 2), (3, 1, 3);
}

teardown { DROP TABLE mr, mq, mm, mg, ms, mk; DROP FUNCTION mm_note(); }

session s1
step mread { WITH a AS (MERGE INTO mm USING ms s ON mm.id = s.id WHEN MATCHED THEN UPDATE SET v = s.v RETURNING mm.id), b AS (MERGE INTO mm USING (VALUES (2)) s(id) ON mm.id = s.id WHEN MATCHED THEN DELETE RETURNING mm.id) SELECT (SELECT count(*) FROM a), (SELECT count(*) FROM b); }
step munread { WITH a AS (MERGE INTO mm USING ms s ON mm.id = s.id WHEN MATCHED THEN UPDATE SET v = s.v), b AS (MERGE INTO mm USING (VALUES (2)) s(id) ON mm.id = s.id WHEN MATCHED THEN DELETE) SELECT 1; }
step minsert { WITH a AS (MERGE INTO mm USING ms s ON mm.id = s.id WHEN MATCHED THEN UPDATE SET v = s.v), b AS (INSERT INTO mm VALUES (7, 2, 7)) SELECT 1; }
step insertm { WITH a AS (INSERT INTO mm VALUES (7, 2, 7) RETURNING id), b AS (MERGE INTO mm USING ms s ON mm.id = s.id WHEN MATCHED THEN DELETE RETURNING mm.id) SELECT a.id, b.id FROM a, b; }
step iunread { WITH a AS (INSERT INTO mm VALUES (7, 2, 7)), b AS (INSERT INTO mm VALUES (8, 2, 8)) SELECT 1; }
step fk { WITH a AS (MERGE INTO mm USING ms s ON mm.id = s.id WHEN MATCHED THEN UPDATE SET k = 8), b AS (INSERT INTO mm VALUES (7, 9, 7)) SELECT 1; }
step leaf { WITH a AS (MERGE INTO mg USING ms s ON mg.id = s.id WHEN MATCHED THEN UPDATE SET v = s.v RETURNING mg.id), b AS (MERGE INTO mg0 USING (VALUES (2)) s(id) ON mg0.id = s.id WHEN MATCHED THEN DELETE RETURNING mg0.id) SELECT (SELECT count(*) FROM a), (SELECT count(*) FROM b); }
step main { WITH a AS (MERGE INTO mm USING (VALUES (2)) s(id) ON mm.id = s.id WHEN MATCHED THEN DELETE) MERGE INTO mm USING ms s ON mm.id = s.id WHEN MATCHED THEN UPDATE SET v = s.v; }
step rowmm { WITH a AS (MERGE INTO mr USING ms s ON mr.id = s.id WHEN MATCHED THEN UPDATE SET v = s.v), b AS (MERGE INTO mr USING (VALUES (2)) s(id) ON mr.id = s.id WHEN MATCHED THEN DELETE) SELECT 1; }
step rowmi { WITH a AS (MERGE INTO mr USING ms s ON mr.id = s.id WHEN MATCHED THEN UPDATE SET v = s.v), b AS (INSERT INTO mr VALUES (7, 2, 7)) SELECT 1; }
step rowfk { WITH a AS (MERGE INTO mr USING ms s ON mr.id = s.id WHEN MATCHED THEN UPDATE SET k = 8), b AS (INSERT INTO mr VALUES (7, 9, 7)) SELECT 1; }
step pmm { WITH a AS (MERGE INTO mq USING (SELECT * FROM ms ORDER BY id LIMIT 9) s ON mq.id = s.id WHEN MATCHED THEN UPDATE SET v = s.v RETURNING mq.id), b AS (MERGE INTO mq USING (VALUES (2)) s(id) ON mq.id = s.id WHEN MATCHED THEN DELETE RETURNING mq.id) SELECT (SELECT count(*) FROM a), (SELECT count(*) FROM b); }
step pleaf { WITH a AS (MERGE INTO mq USING (SELECT * FROM ms ORDER BY id LIMIT 9) s ON mq.id = s.id WHEN MATCHED THEN UPDATE SET v = s.v RETURNING mq.id), b AS (MERGE INTO mq0 USING (VALUES (2)) s(id) ON mq0.id = s.id WHEN MATCHED THEN DELETE RETURNING mq0.id) SELECT (SELECT count(*) FROM a), (SELECT count(*) FROM b); }
step pmi { WITH a AS (MERGE INTO mq USING (SELECT * FROM ms ORDER BY id LIMIT 9) s ON mq.id = s.id WHEN MATCHED THEN DELETE RETURNING mq.id), b AS (INSERT INTO mq VALUES (7, 2, 7) RETURNING id) SELECT (SELECT count(*) FROM a), (SELECT count(*) FROM b); }
step rows { SELECT * FROM mm ORDER BY id; SELECT * FROM mg ORDER BY id; SELECT * FROM mr ORDER BY id; SELECT * FROM mq ORDER BY id; }

permutation mread rows
permutation munread rows
permutation minsert rows
permutation insertm rows
permutation iunread rows
permutation fk rows
permutation leaf rows
permutation main rows
permutation rowmm rows
permutation rowmi rows
permutation rowfk rows
permutation pmm rows
permutation pleaf rows
permutation pmi rows
