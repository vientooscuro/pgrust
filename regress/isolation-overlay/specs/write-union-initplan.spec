# A union's arms fill ahead of the write they feed; one that reads an InitPlan asking whether the transaction has its id would
# answer as before the first row's write, where PostgreSQL runs the InitPlan at that arm (after it). The InitPlan hangs on the
# written node, its reader in the arm: answered as PostgreSQL does or refused (0A000). One that ON CONFLICT's SET, a MERGE
# action or RETURNING reads runs behind the row's write either way, and stays served.
setup
{
  CREATE TABLE xa(k int PRIMARY KEY); CREATE TABLE xb(k int PRIMARY KEY); CREATE TABLE xo(k int, b boolean); CREATE TABLE xu(k int PRIMARY KEY, b boolean); CREATE TABLE xc(k int);
  INSERT INTO xa VALUES (1); INSERT INTO xb VALUES (2); INSERT INTO xu VALUES (1, NULL), (2, NULL);
}
teardown { DROP TABLE xa, xb, xo, xu, xc; }
session s1
step plain { INSERT INTO xo SELECT k, false FROM xa UNION ALL SELECT k, (SELECT pg_current_xact_id_if_assigned() IS NULL) FROM xb; }
step exists { INSERT INTO xo SELECT k, false FROM xa UNION ALL SELECT k, EXISTS (SELECT 1 FROM xb WHERE pg_current_xact_id_if_assigned() IS NULL) FROM xb; }
step twice { INSERT INTO xo SELECT k, false FROM xa UNION ALL SELECT k, (SELECT (SELECT pg_current_xact_id_if_assigned() IS NULL) OR false) FROM xb; }
step conflict { INSERT INTO xu SELECT k, false FROM xa UNION ALL SELECT k, (SELECT pg_current_xact_id_if_assigned() IS NULL) FROM xb ON CONFLICT (k) DO UPDATE SET b = excluded.b; }
step merge { MERGE INTO xu USING (SELECT k, false x FROM xa UNION ALL SELECT k, (SELECT pg_current_xact_id_if_assigned() IS NULL) FROM xb) s ON s.k = xu.k WHEN MATCHED THEN UPDATE SET b = s.x; }
step update { UPDATE xu SET b = s.x FROM (SELECT k, false x FROM xa UNION ALL SELECT k, (SELECT pg_current_xact_id_if_assigned() IS NULL) FROM xb) s WHERE s.k = xu.k; }
step cte { WITH w AS (INSERT INTO xo SELECT k, false FROM xa UNION ALL SELECT k, (SELECT pg_current_xact_id_if_assigned() IS NULL) FROM xb RETURNING k, b) SELECT * FROM w ORDER BY 1; }
step nested { WITH w AS (INSERT INTO xc SELECT k FROM xa RETURNING k), x AS (INSERT INTO xo SELECT k, false FROM w UNION ALL SELECT k, (SELECT pg_current_xact_id_if_assigned() IS NULL) FROM xb RETURNING k, b) SELECT * FROM x ORDER BY 1; }
step setlist { INSERT INTO xu SELECT k, false FROM xa UNION ALL SELECT k, false FROM xb ON CONFLICT (k) DO UPDATE SET b = (SELECT pg_current_xact_id_if_assigned() IS NULL); }
step action { MERGE INTO xu USING (SELECT k FROM xa UNION ALL SELECT k FROM xb) s ON s.k = xu.k WHEN MATCHED THEN UPDATE SET b = (SELECT pg_current_xact_id_if_assigned() IS NULL); }
step returning { INSERT INTO xo SELECT k, false FROM xa UNION ALL SELECT k, true FROM xb RETURNING k, (SELECT pg_current_xact_id_if_assigned() IS NULL) AS b; }
step still { INSERT INTO xo SELECT k, false FROM xa UNION ALL SELECT k, (SELECT count(*) > 0 FROM xb) FROM xb; }
step rows { SELECT * FROM xo ORDER BY k; SELECT * FROM xu ORDER BY k; }
permutation plain rows
permutation exists rows
permutation twice rows
permutation conflict rows
permutation merge rows
permutation update rows
permutation cte rows
permutation nested rows
permutation setlist rows
permutation action rows
permutation returning rows
permutation still rows
