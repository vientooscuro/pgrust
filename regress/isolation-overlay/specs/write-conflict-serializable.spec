# INSERT .. ON CONFLICT that writes nothing (DO NOTHING, or a DO UPDATE whose WHERE rejects the row) has read the row it
# found: under SERIALIZABLE two such transactions that each change the row the other found are a write skew.

setup
{
  CREATE TABLE cs (id int PRIMARY KEY, v int);
  INSERT INTO cs VALUES (1, 0), (2, 0);
  ANALYZE cs;
}

teardown { DROP TABLE cs; }

session s1
setup { BEGIN ISOLATION LEVEL SERIALIZABLE; }
step n1 { INSERT INTO cs VALUES (1, 5) ON CONFLICT (id) DO NOTHING; }
step w1 { INSERT INTO cs VALUES (1, 5) ON CONFLICT (id) DO UPDATE SET v = 7 WHERE cs.v > 0; }
step u1 { UPDATE cs SET v = 1 WHERE id = 2; }
step c1 { COMMIT; }

session s2
setup { BEGIN ISOLATION LEVEL SERIALIZABLE; }
step n2 { INSERT INTO cs VALUES (2, 5) ON CONFLICT (id) DO NOTHING; }
step r2 { SELECT * FROM cs WHERE id = 2; }
step u2 { UPDATE cs SET v = 1 WHERE id = 1; }
step c2 { COMMIT; }
step rows { SELECT * FROM cs ORDER BY id; }

permutation n1 n2 u1 u2 c1 c2 rows
permutation n2 w1 u1 c1 u2 c2 rows
permutation r2 w1 u1 c1 u2 c2 rows
permutation r2 n1 u1 c1 u2 c2 rows
permutation n1 u1 c1 n2 u2 c2 rows
permutation n1 n2 u1 c1 c2 rows
