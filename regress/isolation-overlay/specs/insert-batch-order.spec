# One session: an INSERT of many rows goes into the heap a batch at a time, yet
# it stops at the row, and with the error, that one insert per row stops at, and
# code of the statement or of the table that reads the table sees each row that
# went in before.

setup { CREATE TABLE ibo_src AS SELECT generate_series(1, 300) g; }
setup { CREATE TABLE ibo (k int PRIMARY KEY, v int NOT NULL CHECK (v <> 13)); }
setup { INSERT INTO ibo VALUES (1000, 0); }
setup { CREATE TABLE ibo_seen (k int, n bigint); }
setup { CREATE TABLE ibo_few (k int); }
setup { CREATE FUNCTION ibo_n() RETURNS bigint LANGUAGE sql VOLATILE AS 'SELECT count(*) FROM ibo_few'; }
setup { CREATE TABLE ibo_when (k int); }
setup { CREATE FUNCTION ibo_w() RETURNS bigint LANGUAGE sql VOLATILE AS 'SELECT count(*) FROM ibo_when'; }
setup { CREATE FUNCTION ibo_note() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN INSERT INTO ibo_seen VALUES (NEW.k, 0); RETURN NULL; END $$; }
setup { CREATE TRIGGER t AFTER INSERT ON ibo_when FOR EACH ROW WHEN (ibo_w() % 100 = 0) EXECUTE FUNCTION ibo_note(); }

teardown { DROP TABLE ibo, ibo_src, ibo_seen, ibo_few, ibo_when; DROP FUNCTION ibo_n, ibo_w, ibo_note; }

session s
# a duplicate key at row 200, another error at row 201, and the other way round
step dup_div  { INSERT INTO ibo SELECT CASE g WHEN 200 THEN 1000 ELSE g END, 6000 / (201 - g) FROM ibo_src; }
step div_dup  { INSERT INTO ibo SELECT CASE g WHEN 201 THEN 1000 ELSE g END, 6000 / (200 - g) FROM ibo_src; }
step dup_ck   { INSERT INTO ibo SELECT CASE g WHEN 200 THEN 1000 ELSE g END, CASE g WHEN 201 THEN 13 ELSE 1 END FROM ibo_src; }
step ck_dup   { INSERT INTO ibo SELECT CASE g WHEN 201 THEN 1000 ELSE g END, CASE g WHEN 200 THEN 13 ELSE 1 END FROM ibo_src; }
step dup_null { INSERT INTO ibo SELECT CASE g WHEN 200 THEN 1000 ELSE g END, nullif(g, 201) FROM ibo_src WHERE g <> 13; }
# of two duplicate keys, the first
step dup_dup  { INSERT INTO ibo SELECT CASE g WHEN 200 THEN 150 WHEN 210 THEN 1000 ELSE g END, 1 FROM ibo_src; }
# RETURNING runs over a row that is in: its key's error comes first
step dup_ret  { INSERT INTO ibo SELECT CASE g WHEN 200 THEN 1000 ELSE g END, 1 FROM ibo_src RETURNING 1 / (k - 1000); }
step n        { SELECT count(*) FROM ibo; }
# a volatile function of the source, of a CHECK and of a trigger's WHEN
step src      { INSERT INTO ibo_few SELECT g FROM ibo_src WHERE ibo_n() < 120; }
step src_n    { SELECT count(*), max(k) FROM ibo_few; }
step few      { INSERT INTO ibo_few SELECT g FROM ibo_src WHERE g <= 90; }
step self_ck  { ALTER TABLE ibo_few ADD CHECK (ibo_n() < 100); }
step more     { INSERT INTO ibo_few SELECT g FROM ibo_src WHERE g > 90; }
step when     { INSERT INTO ibo_when SELECT g FROM ibo_src; }
step when_n   { SELECT k FROM ibo_seen ORDER BY k; }

permutation dup_div div_dup dup_ck ck_dup dup_null dup_dup dup_ret n
permutation src src_n
permutation few self_ck more src_n
permutation when when_n
