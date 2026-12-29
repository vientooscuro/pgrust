# MERGE .. WHEN NOT MATCHED BY SOURCE whose target row another session deleted: there is no source row, so no action is left,
# and no WHEN NOT MATCHED THEN INSERT. A MATCHED row deleted so is inserted.

setup
{
  CREATE TABLE mg (id int PRIMARY KEY, v int NOT NULL);
  INSERT INTO mg VALUES (1, 10), (2, 20);
  CREATE TABLE mh (id int, v int);
  INSERT INTO mh VALUES (1, 100);
}

teardown { DROP TABLE mg, mh; }

session s1
step b1 { BEGIN; }
step d1 { DELETE FROM mg WHERE id = 1; }
step d2 { DELETE FROM mg WHERE id = 2; }
step c1 { COMMIT; }

session s2
step upd { MERGE INTO mg t USING mh s ON t.id = s.id WHEN MATCHED THEN UPDATE SET v = s.v WHEN NOT MATCHED THEN INSERT VALUES (s.id, s.v) WHEN NOT MATCHED BY SOURCE THEN UPDATE SET v = t.v + 1; }
step del { MERGE INTO mg t USING mh s ON t.id = s.id WHEN MATCHED THEN UPDATE SET v = s.v WHEN NOT MATCHED THEN INSERT VALUES (s.id, s.v) WHEN NOT MATCHED BY SOURCE THEN DELETE; }
step ret { MERGE INTO mg t USING mh s ON t.id = s.id WHEN MATCHED THEN DO NOTHING WHEN NOT MATCHED THEN INSERT VALUES (s.id, s.v) WHEN NOT MATCHED BY SOURCE THEN UPDATE SET v = 0 RETURNING merge_action(), t.id, t.v; }
step rows { SELECT * FROM mg ORDER BY id; }

permutation b1 d2 upd c1 rows
permutation b1 d2 del c1 rows
permutation b1 d2 ret c1 rows
permutation b1 d1 upd c1 rows
permutation b1 d1 d2 upd c1 rows
