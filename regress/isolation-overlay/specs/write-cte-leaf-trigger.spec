# A BEFORE ROW trigger on one partition alone, whose function counts the other write's table: a routed INSERT's and a moved
# row's order beside a second write shows in the count. Answered as PostgreSQL or refused (0A000). A foreign key on one
# partition alone is checked in PostgreSQL's order too.

setup
{
  CREATE TABLE lt (id int, v int) PARTITION BY RANGE (id);
  CREATE TABLE lt0 PARTITION OF lt FOR VALUES FROM (0) TO (10);
  CREATE TABLE lt1 PARTITION OF lt FOR VALUES FROM (10) TO (20);
  INSERT INTO lt VALUES (1, 0), (11, 0);
  CREATE TABLE lo (id int PRIMARY KEY, v int);
  INSERT INTO lo VALUES (1, 1), (2, 2), (3, 3);
  CREATE TABLE lr (id int CONSTRAINT lr_ref REFERENCES lo, v int);
  CREATE FUNCTION lt_count() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN new.v := (SELECT count(*) FROM lo); RETURN new; END $$;
  CREATE FUNCTION lt_write() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN UPDATE lo SET v = v + 100; RETURN new; END $$;
  CREATE TRIGGER c BEFORE INSERT ON lt1 FOR EACH ROW EXECUTE FUNCTION lt_count();
}

teardown { DROP TABLE lt, lr, lo; DROP FUNCTION lt_count(); DROP FUNCTION lt_write(); }

session s1
step writer { DROP TRIGGER c ON lt1; CREATE TRIGGER w BEFORE INSERT ON lt1 FOR EACH ROW EXECUTE FUNCTION lt_write(); }
step fkleaf { DROP TRIGGER c ON lt1; UPDATE lt SET v = 1; ALTER TABLE lt1 ADD CONSTRAINT lt1_v FOREIGN KEY (v) REFERENCES lo; }
step insmain { WITH d AS (DELETE FROM lo WHERE id = 1) INSERT INTO lt VALUES (12, 0); }
step insinit { WITH d AS (DELETE FROM lo WHERE id = 1) INSERT INTO lt SELECT 12 + max(id) * 0, 0 FROM lo; }
step inscte { WITH i AS (INSERT INTO lt VALUES (12, 0)), d AS (DELETE FROM lo WHERE id = 1) SELECT 1; }
step insret { WITH d AS (DELETE FROM lo WHERE id < 3 RETURNING id) INSERT INTO lt SELECT id + 11, 0 FROM d; }
step movmain { WITH d AS (DELETE FROM lo WHERE id = 1) UPDATE lt SET id = id + 10 WHERE id = 1; }
step movcte { WITH m AS (UPDATE lt SET id = id + 10 WHERE id = 1), d AS (DELETE FROM lo WHERE id = 1) SELECT 1; }
step movtwo { WITH m AS (UPDATE lt SET id = id + 10 WHERE id = 1), d AS (DELETE FROM lo WHERE id = 1 RETURNING id) SELECT * FROM d; }
step insmany { WITH d AS (DELETE FROM lo WHERE id < 3 RETURNING id) INSERT INTO lt SELECT id + 11, 0 FROM d ORDER BY id; }
step fkboth { WITH i AS (INSERT INTO lt VALUES (12, 77)), r AS (INSERT INTO lr VALUES (88, 0)) SELECT 1; }
step rows { SELECT * FROM lt ORDER BY id; SELECT * FROM lo ORDER BY id; }

permutation insmain rows
permutation insinit rows
permutation inscte rows
permutation insret rows
permutation insmany rows
permutation movmain rows
permutation movcte rows
permutation movtwo rows
permutation writer insmain rows
permutation writer inscte rows
permutation writer insret rows
permutation writer movmain rows
permutation fkleaf fkboth rows
