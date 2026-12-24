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
setup { CREATE TABLE ibp (k int PRIMARY KEY, v text) PARTITION BY RANGE (k); }
setup { CREATE TABLE ibp1 PARTITION OF ibp FOR VALUES FROM (0) TO (100); CREATE TABLE ibp2 PARTITION OF ibp FOR VALUES FROM (100) TO (200); }

teardown { DROP TABLE ib_child, ib, ib_src, ibp; }

session a
step ab    { BEGIN; }
step abs   { BEGIN ISOLATION LEVEL SERIALIZABLE; }
step ains  { INSERT INTO ib SELECT g, 'a' FROM ib_src ORDER BY g; }
step acnt  { SELECT count(*), sum(k), min(v), max(v) FROM ib; }
step afk   { INSERT INTO ib_child SELECT g, 1000 + g % 2 FROM ib_src; }
step actid { INSERT INTO ib SELECT g, 'a' FROM ib_src WHERE g BETWEEN 140 AND 160 ORDER BY g RETURNING ctid IS NOT NULL AND k < 0 AS x; }
step apart { INSERT INTO ibp SELECT CASE WHEN g < 90 THEN g ELSE g + 20 END, 'a' FROM ib_src WHERE g <= 95 ORDER BY g; }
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
step ban   { ANALYZE ib; }
step bp    { INSERT INTO ibp VALUES (89, 'b'); }
step block { LOCK TABLE ibp2 IN ACCESS EXCLUSIVE MODE; }
step bc    { COMMIT; }
step br    { ROLLBACK; }

session v
step vac   { VACUUM (FREEZE) ib; }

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
# a row waiting on its key pins no page of the table: VACUUM FREEZE goes through, and the other session's ANALYZE after it
permutation bb b1 actid vac ban bc
# nor does it hold the lock of a partition no row has reached
permutation bb bp apart block bc
