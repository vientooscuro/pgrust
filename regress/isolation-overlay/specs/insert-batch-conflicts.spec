# An INSERT of many rows puts them into the heap a batch at a time and makes
# their index entries after it. Another session must see what one insert per
# row would show it: a key both write waits and then fails or goes in, none of
# the rows shows before the commit, and a serializable reader's conflict is
# found whether its read came before the batch or after it.

setup { CREATE TABLE ib (k int PRIMARY KEY, v text); }
setup { CREATE TABLE ib_src (g int); }
setup { INSERT INTO ib_src SELECT generate_series(1, 300); }
setup { CREATE TABLE ib_child (id int, k int REFERENCES ib); }
setup { INSERT INTO ib VALUES (1000, 'p'), (1001, 'p'); }

teardown { DROP TABLE ib_child, ib, ib_src; }

session a
step ab    { BEGIN; }
step abs   { BEGIN ISOLATION LEVEL SERIALIZABLE; }
step ains  { INSERT INTO ib SELECT g, 'a' FROM ib_src ORDER BY g; }
step acnt  { SELECT count(*), sum(k), min(v), max(v) FROM ib; }
step afk   { INSERT INTO ib_child SELECT g, 1000 + g % 2 FROM ib_src; }
step ac    { COMMIT; }
step ar    { ROLLBACK; }

session b
step bb    { BEGIN; }
step bbs   { BEGIN ISOLATION LEVEL SERIALIZABLE; }
step b1    { INSERT INTO ib VALUES (150, 'b'); }
step bmany { INSERT INTO ib SELECT g + 140, 'b' FROM ib_src; }
step bfar  { INSERT INTO ib SELECT g + 5000, 'b' FROM ib_src; }
step bcnt  { SELECT count(*), sum(k), min(v), max(v) FROM ib; }
step bdel  { DELETE FROM ib WHERE k = 1001; }
step bc    { COMMIT; }
step br    { ROLLBACK; }

# the other session's one key, then many, against a batch not committed yet
permutation ab ains b1 ac bcnt
permutation ab ains b1 ar bcnt
permutation ab ains bmany ac bcnt
permutation ab ains bmany ar bcnt
# the batch waits for the other session's key
permutation bb b1 ains bc acnt
permutation bb b1 ains br acnt
permutation bb b1 ab ains bc ac acnt
# nothing shows before the commit
permutation ab ains bcnt ac bcnt
# the foreign key's checks run at the end of the statement
permutation bb bdel afk bc acnt
permutation bb bdel afk br acnt
permutation ab afk bdel ac bcnt
# write skew: each reads the table before the other's batch, or after it
permutation abs bbs acnt bcnt ains bfar ac bc
permutation abs bbs acnt ains bcnt bfar ac bc
permutation abs bbs ains bfar acnt bcnt ac bc
permutation abs bbs acnt bcnt ains ac bfar bc
