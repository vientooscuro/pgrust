# A MERGE in a data-modifying CTE under a SELECT fires its target's statement triggers for its actions' commands, and
# writes through a partitioned root.

setup
{
  CREATE TABLE mt (id int PRIMARY KEY, v int);
  INSERT INTO mt VALUES (1, 1), (2, 2);
  CREATE TABLE mp (id int, v int) PARTITION BY RANGE (id);
  CREATE TABLE mp0 PARTITION OF mp FOR VALUES FROM (0) TO (10);
  INSERT INTO mp VALUES (1, 1), (2, 2);
  CREATE TABLE ms (id int, v int);
  INSERT INTO ms VALUES (1, 10), (3, 30);
  CREATE FUNCTION mt_note() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN RAISE NOTICE '% %', tg_when, tg_op; RETURN NULL; END $$;
  CREATE TRIGGER b BEFORE INSERT OR UPDATE OR DELETE ON mt FOR EACH STATEMENT EXECUTE FUNCTION mt_note();
  CREATE TRIGGER a AFTER INSERT OR UPDATE OR DELETE ON mt FOR EACH STATEMENT EXECUTE FUNCTION mt_note();
}

teardown { DROP TABLE mt, mp, ms; DROP FUNCTION mt_note(); }

session s1
step upd { WITH m AS (MERGE INTO mt USING ms s ON mt.id = s.id WHEN MATCHED THEN UPDATE SET v = s.v RETURNING mt.id, mt.v) SELECT * FROM m; }
step del { WITH m AS (MERGE INTO mt USING ms s ON mt.id = s.id WHEN MATCHED THEN DELETE RETURNING mt.id) SELECT * FROM m; }
step part { WITH m AS (MERGE INTO mp USING ms s ON mp.id = s.id WHEN MATCHED THEN UPDATE SET v = s.v RETURNING mp.id, mp.v) SELECT * FROM m; }
step rows { SELECT * FROM mt ORDER BY id; SELECT * FROM mp ORDER BY id; }

permutation upd rows
permutation del rows
permutation part rows
