# Writes through a partitioned root in a data-modifying CTE, whose leaves' rows come out of bitmap scans, SubPlan filters or a
# merge join: the statement is served; the recheck of a concurrently updated row there is refused (0A000), where PostgreSQL
# 19 answers step bitmap with rows 1|11, 2|2 and 11|11.

setup
{
  CREATE TABLE pt (id int PRIMARY KEY, v int) PARTITION BY RANGE (id);
  CREATE TABLE pt0 PARTITION OF pt FOR VALUES FROM (0) TO (10);
  CREATE TABLE pt1 PARTITION OF pt FOR VALUES FROM (10) TO (20);
  INSERT INTO pt VALUES (1, 1), (2, 2), (11, 11), (12, 12);
  CREATE TABLE ps (id int, v int);
  INSERT INTO ps VALUES (1, 1), (11, 1);
}

teardown { DROP TABLE pt, ps; }

session s1
step b1 { BEGIN; }
step u1 { UPDATE pt SET v = v + 10 WHERE id = 1; }
step c1 { COMMIT; }

session s2
step bitmap { SET enable_seqscan = off; SET enable_indexscan = off; WITH d AS (DELETE FROM pt WHERE id < 12 RETURNING id, v) SELECT * FROM d ORDER BY id; }
step sub { WITH d AS (DELETE FROM pt WHERE v > 11 OR EXISTS (SELECT 1 FROM ps WHERE ps.id = pt.id) RETURNING id) SELECT count(*) FROM d; }
step merge { SET enable_hashjoin = off; SET enable_nestloop = off; WITH d AS (DELETE FROM pt USING ps WHERE pt.id = ps.id RETURNING pt.id) SELECT count(*) FROM d; }
step upd { SET enable_seqscan = off; SET enable_indexscan = off; WITH d AS (UPDATE pt SET v = 0 WHERE id < 12 RETURNING id, v) SELECT * FROM d ORDER BY id; }
step rows { RESET ALL; SELECT * FROM pt ORDER BY id; }

permutation bitmap rows
permutation sub rows
permutation merge rows
permutation upd rows
permutation b1 u1 bitmap c1 rows
