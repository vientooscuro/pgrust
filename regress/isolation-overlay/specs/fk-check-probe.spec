# The check of a new foreign key looks the referenced key up in its index and
# locks the row: a change of that row that is in flight is waited for, and what
# the row became decides.

setup { CREATE TABLE fkp_pk (a int, b text, v int, PRIMARY KEY (a, b)); }
setup { INSERT INTO fkp_pk SELECT g, 'k' || g, 0 FROM generate_series(1, 9) g; }
setup { CREATE TABLE fkp (x varchar(9), y smallint, FOREIGN KEY (x, y) REFERENCES fkp_pk (b, a)); }

teardown { DROP TABLE fkp, fkp_pk; }

session s1
step rc    { BEGIN ISOLATION LEVEL READ COMMITTED; SELECT count(*) FROM fkp; }
step rr    { BEGIN ISOLATION LEVEL REPEATABLE READ; SELECT count(*) FROM fkp; }
step ins   { INSERT INTO fkp VALUES ('k5', 5); }
step other { INSERT INTO fkp VALUES ('k5', 6); }
step nul   { INSERT INTO fkp VALUES ('nokey', NULL); }
step c1    { COMMIT; }
step n     { SELECT count(*) FROM fkp; }
step warm  { INSERT INTO fkp VALUES ('k6', 6); }
step plain { INSERT INTO fkp VALUES ('k5', 5); }

session s2
step b2    { BEGIN; }
step val   { UPDATE fkp_pk SET v = 1 WHERE a = 5; }
step key   { UPDATE fkp_pk SET a = 50 WHERE a = 5; }
step back  { UPDATE fkp_pk SET a = 5 WHERE a = 50; }
step del   { DELETE FROM fkp_pk WHERE a = 5; }
step new   { INSERT INTO fkp_pk VALUES (5, 'k5', 2); }
step hold  { LOCK TABLE fkp_pk IN ACCESS EXCLUSIVE MODE; }
step ridx  { REINDEX TABLE fkp_pk; }
step move  { DELETE FROM fkp_pk WHERE a = 5; CLUSTER fkp_pk USING fkp_pk_pkey; }
step ridxc { REINDEX INDEX CONCURRENTLY fkp_pk_pkey; }
step c2    { COMMIT; }
step r2    { ROLLBACK; }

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
