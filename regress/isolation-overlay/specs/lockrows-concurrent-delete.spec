# A row lock under a transaction snapshot tells a row deleted since the snapshot
# from one updated since: ExecLockRows' two texts of 40001.

setup
{
  CREATE TABLE lcd_a (id int PRIMARY KEY, v int);
  CREATE TABLE lcd_c (id int REFERENCES lcd_a);
  INSERT INTO lcd_a SELECT g, g FROM generate_series(1, 3) g;
}

teardown { DROP TABLE lcd_c, lcd_a; }

session s1
step b1     { BEGIN; }
step del    { DELETE FROM lcd_a WHERE id = 2; }
step upd    { UPDATE lcd_a SET v = 9 WHERE id = 2; }
step key    { UPDATE lcd_a SET id = 9 WHERE id = 2; }
step c1     { COMMIT; }

session s2
step rc     { BEGIN; SELECT count(*) FROM lcd_a; }
step rr     { BEGIN ISOLATION LEVEL REPEATABLE READ; SELECT count(*) FROM lcd_a; }
step ser    { BEGIN ISOLATION LEVEL SERIALIZABLE; SELECT count(*) FROM lcd_a; }
step lock   { SELECT * FROM lcd_a WHERE id = 2 FOR UPDATE; }
step nokey  { SELECT * FROM lcd_a WHERE id = 2 FOR NO KEY UPDATE; }
step share  { SELECT * FROM lcd_a WHERE id = 2 FOR SHARE; }
step keysh  { SELECT * FROM lcd_a WHERE id = 2 FOR KEY SHARE; }
step nowait { SELECT * FROM lcd_a WHERE id = 2 FOR UPDATE NOWAIT; }
step skip   { SELECT * FROM lcd_a WHERE id = 2 FOR UPDATE SKIP LOCKED; }
step top    { SELECT * FROM lcd_a ORDER BY v LIMIT 2 FOR UPDATE; }
step fk     { INSERT INTO lcd_c VALUES (2); }
step c2     { COMMIT; }

permutation b1 del rr lock c1 c2
permutation b1 del rr nokey c1 c2
permutation b1 del rr share c1 c2
permutation b1 del rr keysh c1 c2
permutation b1 del rr top c1 c2
permutation b1 del rr fk c1 c2
permutation b1 del ser lock c1 c2
permutation b1 del rc lock c1 c2
permutation rr del lock c2
permutation rr del nowait c2
permutation rr del skip c2
permutation b1 upd rr lock c1 c2
permutation rr upd skip c2
permutation b1 upd rr keysh c1 c2
permutation b1 key rr keysh c1 c2
