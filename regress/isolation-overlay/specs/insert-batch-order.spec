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
setup { CREATE TABLE ibo_bef (k int, n bigint); }
setup { CREATE FUNCTION ibo_count() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN SELECT count(*) INTO NEW.n FROM ibo_bef; RETURN NEW; END $$; }
setup { CREATE TRIGGER t BEFORE INSERT ON ibo_bef FOR EACH ROW EXECUTE FUNCTION ibo_count(); }
setup { CREATE TABLE ibo_id (id serial PRIMARY KEY, k int UNIQUE); }
setup { CREATE TABLE ibo_always (id int GENERATED ALWAYS AS IDENTITY PRIMARY KEY, k int, w int); CREATE INDEX ibo_w1 ON ibo_always ((60 / (w - 40))); }
setup { CREATE FUNCTION ibo_cmp(int, int) RETURNS int LANGUAGE plpgsql IMMUTABLE AS $$ BEGIN PERFORM set_config('ibo.n', '1', false); RETURN btint4cmp($1, $2); END $$; }
setup { CREATE OPERATOR FAMILY ibo_fam USING btree; }
setup { CREATE OPERATOR CLASS ibo_ops FOR TYPE int USING btree FAMILY ibo_fam AS OPERATOR 1 <, OPERATOR 2 <=, OPERATOR 3 =, OPERATOR 4 >=, OPERATOR 5 >, FUNCTION 1 ibo_cmp(int, int); }
setup { CREATE TABLE ibo_opc (k int, v text); CREATE INDEX ON ibo_opc (k ibo_ops); }

teardown { DROP TABLE ibo_bef, ibo_id, ibo_always, ibo_opc, ibo, ibo_src, ibo_seen, ibo_few, ibo_when; DROP OPERATOR FAMILY ibo_fam USING btree; DROP FUNCTION ibo_cmp(int, int); DROP FUNCTION ibo_count, ibo_n, ibo_w, ibo_note; }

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
# a BEFORE trigger that counts the rows
step bef      { INSERT INTO ibo_bef SELECT g FROM ibo_src; }
step bef_n    { SELECT count(*), sum(n), count(*) FILTER (WHERE n = k - 1) AS seen_all_before FROM ibo_bef; }
# a failed statement spends no more of a sequence than the rows it reached
step ser      { INSERT INTO ibo_id (k) SELECT CASE g WHEN 20 THEN 1 ELSE g END FROM ibo_src; }
step ser_n    { INSERT INTO ibo_id (k) VALUES (1000) RETURNING id; }
step idn      { INSERT INTO ibo_always (k, w) SELECT g, g + 20 FROM ibo_src; }
step idn_n    { INSERT INTO ibo_always (k, w) VALUES (1000, 0) RETURNING id; }
# the transaction has no id until a row goes in; a comparison written in PL/pgSQL runs from the second row on
step xid      { INSERT INTO ibo_few SELECT CASE WHEN pg_current_xact_id_if_assigned() IS NULL THEN 1 ELSE 2 END FROM ibo_src; }
step xid_n    { SELECT k, count(*) FROM ibo_few GROUP BY k ORDER BY k; }
step opc      { INSERT INTO ibo_opc SELECT g, coalesce(current_setting('ibo.n', true), '-') FROM ibo_src WHERE g <= 5; }
step opc_n    { SELECT k, v FROM ibo_opc ORDER BY k + 0; }

permutation dup_div div_dup dup_ck ck_dup dup_null dup_dup dup_ret n
permutation src src_n
permutation few self_ck more src_n
permutation when when_n
permutation bef bef_n
permutation ser ser_n idn idn_n
permutation xid xid_n
permutation opc opc_n
