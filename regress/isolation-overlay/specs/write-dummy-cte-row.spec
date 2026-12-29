# A DELETE or UPDATE whose WHERE is never true, beside a materialized CTE: the plan keeps the CTE's whole row for the recheck
# though nothing scans it.

setup
{
  CREATE TABLE dt (a int PRIMARY KEY, b int NOT NULL);
  INSERT INTO dt VALUES (1, 1), (2, 2);
  CREATE TABLE ds (k int);
  INSERT INTO ds VALUES (1);
}

teardown { DROP TABLE dt, ds; }

session s1
step del { WITH c AS MATERIALIZED (SELECT k FROM ds) DELETE FROM dt WHERE a >= NULL::int AND NOT EXISTS (SELECT 1 FROM c WHERE c.k = dt.a) RETURNING *; }
step upd { WITH c AS MATERIALIZED (SELECT k FROM ds) UPDATE dt SET b = 5 WHERE false AND NOT EXISTS (SELECT 1 FROM c WHERE c.k = dt.a) RETURNING *; }
step join { WITH c AS MATERIALIZED (SELECT k FROM ds) UPDATE dt SET b = c.k FROM c WHERE c.k = dt.a AND 1 = 0; }
step rows { SELECT * FROM dt ORDER BY a; }

permutation del rows
permutation upd rows
permutation join rows
