# An UPDATE whose index insert fails while it holds the leaf, a leaf its own
# index scan found dead items on. The end of the scan flags those items under
# the leaf's lock, so a failed insert that left it held made the session wait
# on itself, and with it everyone who needed the leaf or the predicate lock
# partition.

setup { CREATE TABLE ixerr (k int, v text); }
setup { ALTER TABLE ixerr ALTER v SET STORAGE EXTERNAL; }
setup { CREATE INDEX ixerr_k_v ON ixerr (k, v); }
setup { CREATE TABLE ixerr_other (id int PRIMARY KEY, x int); }
setup { INSERT INTO ixerr SELECT g, 'a' FROM generate_series(1, 20) g; }
setup { INSERT INTO ixerr_other VALUES (1, 0); }
setup { VACUUM ANALYZE ixerr; }
setup { VACUUM ANALYZE ixerr_other; }
# the dead item: k = 1 has an index entry of the old version, then the live one
setup { UPDATE ixerr SET v = 'b' WHERE k = 1; }

teardown { DROP TABLE ixerr, ixerr_other; }

session w
setup     { SET enable_seqscan = off; SET enable_bitmapscan = off; }
step wb   { BEGIN ISOLATION LEVEL SERIALIZABLE; }
step wr   { SELECT x FROM ixerr_other WHERE id = 1; }
step wu   { UPDATE ixerr SET v = 'c' WHERE k = 1; }
step wbig { UPDATE ixerr SET v = repeat('x', 3000) WHERE k = 1; }
step wc   { COMMIT; }

session r
setup     { SET enable_seqscan = off; SET enable_bitmapscan = off; }
step rb   { BEGIN ISOLATION LEVEL SERIALIZABLE; }
step rr   { SELECT v FROM ixerr WHERE k = 20; }
step rc   { COMMIT; }

session t
setup     { SET enable_seqscan = off; SET enable_bitmapscan = off; }
step tb   { BEGIN ISOLATION LEVEL SERIALIZABLE; }
step tu   { UPDATE ixerr_other SET x = 1 WHERE id = 1; }
step tc   { COMMIT; }

# any error under the leaf's lock: the new index row is too long
permutation wbig rr

# w is the pivot (r reads w's leaf, w reads what t wrote and committed), and
# learns it from the leaf's conflict check
permutation rb wb tb wr rr tu tc wu wc rc
