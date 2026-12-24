# The check of a new foreign key looks the referenced key up in its index and
# locks the row: a change of that row that is in flight is waited for, and what
# the row became decides.
#
# The expected output is what a live PostgreSQL 19.0 printed. Its text for a
# parent deleted under REPEATABLE READ is "concurrent delete"; PostgreSQL 18
# says "concurrent update" there.

setup { CREATE TABLE fkp_pk (a int, b text, v int, PRIMARY KEY (a, b)); }
setup { INSERT INTO fkp_pk SELECT g, 'k' || g, 0 FROM generate_series(1, 9) g; }
setup { CREATE TABLE fkp (x varchar(9), y smallint, FOREIGN KEY (x, y) REFERENCES fkp_pk (b, a)); }

# a check that waits for the end of the transaction, one of a table by itself, partitions whose columns stand in another order
setup { CREATE TABLE fkp_late (x text, y int, FOREIGN KEY (y, x) REFERENCES fkp_pk DEFERRABLE INITIALLY DEFERRED); }
setup { CREATE TABLE fkp_self (id int PRIMARY KEY, up int REFERENCES fkp_self); }
setup { CREATE TABLE fkp_part (p int, x text, y int, FOREIGN KEY (y, x) REFERENCES fkp_pk) PARTITION BY LIST (p); }
setup { CREATE TABLE fkp_part1 (y int, gone int, x text, p int); ALTER TABLE fkp_part1 DROP gone; ALTER TABLE fkp_part ATTACH PARTITION fkp_part1 FOR VALUES IN (1); }
# keys whose two sides are of different types
setup { CREATE TABLE fkp_date (a date PRIMARY KEY); INSERT INTO fkp_date SELECT '2000-01-01'::date + g * 37 FROM generate_series(-400, 400) g; CREATE TABLE fkp_ts (a timestamp REFERENCES fkp_date); }
# an owner that is no superuser
setup { CREATE ROLE regress_fkp_owner; CREATE TABLE fkp_own (a int PRIMARY KEY); INSERT INTO fkp_own VALUES (1); CREATE TABLE fkp_of (a int REFERENCES fkp_own); ALTER TABLE fkp_own OWNER TO regress_fkp_owner; GRANT USAGE ON SCHEMA public TO regress_fkp_owner; }
setup { CREATE ROLE regress_fkp_mid; }

teardown { DROP TABLE fkp, fkp_late, fkp_part, fkp_self, fkp_pk, fkp_ts, fkp_date, fkp_of, fkp_own; REVOKE USAGE ON SCHEMA public FROM regress_fkp_owner; GRANT USAGE ON SCHEMA public TO PUBLIC; DROP ROLE regress_fkp_owner, regress_fkp_mid; }

session s1
step rc    { BEGIN ISOLATION LEVEL READ COMMITTED; SELECT count(*) FROM fkp; }
step rr    { BEGIN ISOLATION LEVEL REPEATABLE READ; SELECT count(*) FROM fkp; }
step ser   { BEGIN ISOLATION LEVEL SERIALIZABLE; SELECT count(*) FROM fkp; }
step ins   { INSERT INTO fkp VALUES ('k5', 5); }
step other { INSERT INTO fkp VALUES ('k5', 6); }
step nul   { INSERT INTO fkp VALUES ('nokey', NULL); }
step c1    { COMMIT; }
step n     { SELECT count(*) FROM fkp; }
step warm  { INSERT INTO fkp VALUES ('k6', 6); }
step late  { INSERT INTO fkp_late VALUES ('k5', 5); }
step lnew  { INSERT INTO fkp_late VALUES ('late', 77); }
step ro    { SET TRANSACTION READ ONLY; }
step self1 { INSERT INTO fkp_self VALUES (1, 2), (2, 3), (3, 1), (4, 4); }
step self2 { INSERT INTO fkp_self VALUES (5, 6), (7, 8); }
step part  { INSERT INTO fkp_part VALUES (1, 'k5', 5); }
step pbad  { INSERT INTO fkp_part VALUES (1, 'k5', 6); }
step types { INSERT INTO fkp_ts SELECT '2000-01-01'::timestamp + g * interval '37 days' FROM generate_series(-400, 400) g; SELECT count(*) FROM fkp_ts; }
step tbad  { INSERT INTO fkp_ts VALUES ('2000-01-01 00:00:01'); }
step own   { INSERT INTO fkp_of VALUES (1); }
step obad  { INSERT INTO fkp_of VALUES (2); }
step nosel { REVOKE SELECT ON fkp_own FROM regress_fkp_owner; }
step noupd { GRANT SELECT ON fkp_own TO regress_fkp_owner; REVOKE UPDATE ON fkp_own FROM regress_fkp_owner; }
step noexe { GRANT UPDATE ON fkp_own TO regress_fkp_owner; REVOKE EXECUTE ON FUNCTION int4eq(int, int) FROM PUBLIC; }
step exe   { GRANT EXECUTE ON FUNCTION int4eq(int, int) TO PUBLIC; }
step nouse { REVOKE USAGE ON SCHEMA public FROM regress_fkp_owner, PUBLIC; }
step use   { GRANT USAGE ON SCHEMA public TO regress_fkp_owner, PUBLIC; }
step super { ALTER ROLE regress_fkp_owner SUPERUSER; }
step nosup { ALTER ROLE regress_fkp_owner NOSUPERUSER; }
step noall { REVOKE ALL ON fkp_own FROM regress_fkp_owner; }
step chain { GRANT pg_read_all_data, pg_write_all_data TO regress_fkp_mid; GRANT regress_fkp_mid TO regress_fkp_owner; }
step cut   { REVOKE pg_write_all_data FROM regress_fkp_mid; }
step save  { BEGIN; SAVEPOINT a; GRANT ALL ON fkp_own TO regress_fkp_owner; }
step undo  { ROLLBACK TO a; }
step tmo   { SET statement_timeout = '700ms'; }
step notmo { RESET statement_timeout; }
step plain { INSERT INTO fkp VALUES ('k5', 5); }

session s2
step b2    { BEGIN; }
step val   { UPDATE fkp_pk SET v = 1 WHERE a = 5; }
step key   { UPDATE fkp_pk SET a = 50 WHERE a = 5; }
step back  { UPDATE fkp_pk SET a = 5 WHERE a = 50; }
step del   { DELETE FROM fkp_pk WHERE a = 5; }
step pnew  { INSERT INTO fkp_pk VALUES (77, 'late', 0); }
step new   { INSERT INTO fkp_pk VALUES (5, 'k5', 2); }
step hold  { LOCK TABLE fkp_pk IN ACCESS EXCLUSIVE MODE; }
step ridx  { REINDEX TABLE fkp_pk; }
step move  { DELETE FROM fkp_pk WHERE a = 5; CLUSTER fkp_pk USING fkp_pk_pkey; }
step ridxc { REINDEX INDEX CONCURRENTLY fkp_pk_pkey; }
step c2    { COMMIT; }
step r2    { ROLLBACK; }
step row   { SELECT a FROM fkp_own WHERE a = 1 FOR UPDATE; }
step take  { REVOKE ALL ON fkp_own FROM regress_fkp_owner; }

session s3
step take3 { REVOKE ALL ON fkp_own FROM regress_fkp_owner; }

permutation rc ins other c1
permutation rc nul c1 n
# a change of another column is not waited for
permutation b2 val rc ins c2 c1 n
permutation b2 key rc ins c2 c1
permutation b2 key rc ins r2 c1 n
permutation b2 key back rc ins c2 c1 n
permutation b2 del rc ins c2 c1
permutation b2 del new rc ins c2 c1
permutation b2 del rc ins r2 c1 n
permutation rr b2 key ins c2 c1
permutation rr b2 key c2 ins c1
permutation rr b2 val c2 ins c1
# the row stays locked for the transaction
permutation rc ins b2 del c1 r2
permutation rc ins b2 key c1 r2
permutation rc ins b2 val c2 c1 n
# the index is rebuilt, or the row goes with it, while the check waits for the table; the lookup is kept from an earlier check or not
permutation b2 hold ridx plain c2 n
permutation warm b2 hold ridx plain c2 n
permutation warm b2 hold move plain c2 n
# another index takes the constraint over between two checks
permutation warm ridxc plain other n
# the parent goes, for a snapshot that saw it
permutation rr b2 del ins c2 c1
permutation rr b2 del c2 ins c1
permutation ser b2 del ins c2 c1
permutation ser b2 key ins c2 c1
permutation ser b2 val c2 ins c1 n
# deferred: the parent may come later, or go; a transaction turned read-only cannot lock it
permutation rc late lnew b2 pnew c2 c1
permutation rc late lnew c1
permutation rc late b2 del c1 r2
permutation rc late ro c1
permutation self1 self2
permutation types tbad
permutation b2 val part pbad del r2
permutation b2 del part c2
# the owner's rights decide, not the inserting user's
permutation own obad nosel own obad noupd own obad noexe own obad exe own obad
permutation own nouse own use own
permutation own noall own super own nosup own
permutation own noall own chain own cut own
permutation own noall own save own undo own c1
# taken by another session between two checks of a transaction, and while a check waits for the row
permutation rc own take own c1
permutation own b2 row own take3 c2 own
# a check cancelled while it waits, then the same key again
permutation own b2 row tmo own(*) notmo r2 own obad
