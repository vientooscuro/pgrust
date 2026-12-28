# Writes and row locks whose recheck of a concurrently updated row has no form here: the statement is served, and where the
# recheck is met it is refused (0A000). PostgreSQL 19 answers steps upd, mer and del after c1 with the rechecked rows:
# upd 1|101 and 2|102, mer 1, 2 and 3, del 2.
# Under REPEATABLE READ both raise 40001.

setup
{
  CREATE TABLE ra (id int PRIMARY KEY, v int);
  INSERT INTO ra VALUES (1, 1), (2, 2);
  CREATE TABLE rs (id int, v int);
  INSERT INTO rs VALUES (1, 10), (2, 20), (3, 30);
  CREATE TABLE rl (id int, v int);
}

teardown { DROP TABLE ra, rs, rl; }

session s1
step b1 { BEGIN; }
step u1 { UPDATE ra SET v = v WHERE id = 1; }
step u3 { UPDATE rs SET v = v; }
step c1 { COMMIT; }

session s2
setup { SET enable_mergejoin = off; }
step upd { WITH i AS (INSERT INTO rl SELECT g, (SELECT v FROM ra WHERE id = 1) FROM generate_series(1, 2) g RETURNING id) UPDATE ra SET v = v + 100 WHERE id IN (SELECT id FROM i) RETURNING id, v; }
step mer { WITH m AS (MERGE INTO ra USING (SELECT s.id, sum(s.v) v FROM rs s GROUP BY s.id) s ON ra.id = s.id WHEN MATCHED THEN UPDATE SET v = s.v WHEN NOT MATCHED THEN INSERT VALUES (s.id, s.v) RETURNING s.id) SELECT id FROM m ORDER BY id; }
step del { WITH q AS (SELECT EXISTS (SELECT 1 FROM rs WHERE v = 11) e), d AS (DELETE FROM ra WHERE v < 9 AND NOT (SELECT e FROM q) RETURNING id) SELECT count(*), (SELECT e FROM q) FROM d; }
step rr { BEGIN ISOLATION LEVEL REPEATABLE READ; SELECT 1; }
step r2 { ROLLBACK; }
step rows { SELECT * FROM ra ORDER BY id; }

permutation upd rows
permutation mer rows
permutation del rows
permutation b1 u3 upd c1 rows
permutation b1 u1 upd c1 rows
permutation b1 u1 mer c1 rows
permutation b1 u1 del c1 rows
permutation b1 u1 rr mer c1 r2 rows
