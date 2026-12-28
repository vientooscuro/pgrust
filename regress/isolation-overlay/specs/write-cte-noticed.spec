# The order of a statement's writes where a trigger or a function sees it: the main plan first, pulling a CTE only as its
# reader does, then each CTE left, the later one first, its statement triggers at its own first call and end. Answered as
# PostgreSQL or refused (0A000).

setup
{
  CREATE TABLE na (id int);
  INSERT INTO na VALUES (1);
  CREATE TABLE nt (id int PRIMARY KEY, v int);
  CREATE TABLE no (id int, n int DEFAULT 0);
  CREATE TABLE ni (id int);
  CREATE TABLE ns (id int, qty int);
  INSERT INTO ns VALUES (1, 5), (2, 7);
  CREATE TABLE nr (total int, lim int);
  INSERT INTO nr VALUES (0, 0);
  CREATE TABLE nc (x int);
  INSERT INTO nc VALUES (3);
  CREATE SEQUENCE nq;
  CREATE FUNCTION n_double() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN UPDATE nt SET v = v * 2; RETURN NULL; END $$;
  CREATE FUNCTION n_count() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN UPDATE no SET n = n + 1; RETURN NULL; END $$;
  CREATE FUNCTION n_total() RETURNS int LANGUAGE plpgsql AS $$ BEGIN RETURN (SELECT sum(qty) FROM ns); END $$;
  CREATE TRIGGER b BEFORE DELETE ON na FOR EACH STATEMENT EXECUTE FUNCTION n_double();
  CREATE TRIGGER b BEFORE INSERT ON ni FOR EACH STATEMENT EXECUTE FUNCTION n_count();
}

teardown { DROP TABLE na, nt, no, ni, ns, nr, nc; DROP SEQUENCE nq; DROP FUNCTION n_double(); DROP FUNCTION n_count(); DROP FUNCTION n_total(); }

session s1
step stmt1 { WITH c AS (DELETE FROM na WHERE id = 1 RETURNING id) INSERT INTO nt VALUES (1, 10); }
step stmt2 { WITH o AS (INSERT INTO no VALUES (1) RETURNING id), i AS (INSERT INTO ni SELECT id FROM o) SELECT id FROM o; }
step row { INSERT INTO nt VALUES (1, 10); }
step stmt3 { WITH c AS (DELETE FROM na WHERE id = 1 RETURNING id), d AS (UPDATE nt SET v = v + 1 RETURNING id) SELECT 1; }
step fnset { WITH c AS (UPDATE ns SET qty = 0) UPDATE nr SET total = n_total(), lim = (SELECT max(x) FROM nc); }
step fnins { WITH c AS (UPDATE ns SET qty = 0) INSERT INTO nr SELECT n_total(), (SELECT max(x) FROM nc); }
step fnone { WITH c AS (UPDATE ns SET qty = 0) INSERT INTO nr SELECT n_total(), 1; }
step fntwo { WITH c AS (UPDATE ns SET qty = 1), d AS (INSERT INTO nr VALUES (n_total(), 2)) SELECT 1; }
step fnsel { WITH c AS (UPDATE ns SET qty = 1) SELECT n_total(); }
step fnread { WITH c AS (UPDATE ns SET qty = 1 RETURNING id) SELECT id, n_total() FROM c; }
step fncheck { ALTER TABLE nr ADD CHECK (total + n_total() < 13); WITH c AS (UPDATE ns SET qty = 100) INSERT INTO nr VALUES (0, 9); }
step seq { WITH c AS (INSERT INTO nr VALUES (nextval('nq'), 7)), d AS (INSERT INTO nr VALUES (nextval('nq'), 8)) SELECT 1; }
step rows { SELECT * FROM nt; SELECT * FROM no; SELECT * FROM nr ORDER BY 2, 1; SELECT * FROM ns; }

permutation stmt1 rows
permutation stmt2 rows
permutation row stmt3 rows
permutation fnset rows
permutation fnins rows
permutation fnone rows
permutation fntwo rows
permutation fnsel rows
permutation fnread rows
permutation fncheck rows
permutation seq rows
