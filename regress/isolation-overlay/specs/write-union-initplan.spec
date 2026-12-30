# A union's arms fill ahead of the write they feed. An InitPlan an arm reads PostgreSQL runs when that arm first asks for it:
# after the rows of the arms before it are written. One that may see them (whether the transaction has its id, a VOLATILE
# function, a user function not declared IMMUTABLE) is answered as PostgreSQL does or refused (0A000), wherever it hangs and
# whichever way the arms are filled. Served: one ON CONFLICT's SET, a MERGE action or RETURNING reads (behind the row's write
# either way), one read above the union, and one every arm up to its reader asks for each row it hands on, as a tenant's
# filter over the union does: the first row written has asked it.
setup
{
  CREATE TABLE xa(k int PRIMARY KEY); CREATE TABLE xb(k int PRIMARY KEY); CREATE TABLE xo(k int, b boolean); CREATE TABLE xu(k int PRIMARY KEY, b boolean); CREATE TABLE xc(k int);
  CREATE TABLE xt(k int, v bigint); CREATE FUNCTION xn() RETURNS bigint LANGUAGE plpgsql VOLATILE AS 'BEGIN RETURN (SELECT count(*) FROM xt); END'; CREATE FUNCTION xs() RETURNS bigint LANGUAGE plpgsql STABLE AS 'BEGIN RETURN (SELECT count(*) FROM xt); END';
  CREATE FUNCTION xi() RETURNS boolean LANGUAGE plpgsql STABLE AS 'BEGIN RETURN pg_current_xact_id_if_assigned() IS NULL; END'; CREATE FUNCTION xk(int) RETURNS int LANGUAGE plpgsql IMMUTABLE AS 'BEGIN RETURN $1 + 1; END';
  CREATE TABLE xv(k int PRIMARY KEY, v bigint); CREATE FUNCTION xn2() RETURNS bigint LANGUAGE plpgsql VOLATILE AS 'BEGIN RETURN (SELECT count(*) FROM xv); END';
  CREATE FUNCTION ten() RETURNS int LANGUAGE plpgsql STABLE AS 'BEGIN RETURN 1; END'; CREATE TABLE xe(k int);
  INSERT INTO xa VALUES (1); INSERT INTO xb VALUES (2); INSERT INTO xu VALUES (1, NULL), (2, NULL);
}
teardown { DROP TABLE xa, xb, xo, xu, xc, xt, xv, xe; DROP FUNCTION ten(), xn(), xn2(), xs(), xi(), xk(int); }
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
step volatile { INSERT INTO xt SELECT k, 0 FROM xa UNION ALL SELECT k, (SELECT xn()) FROM xb; }
step stable { INSERT INTO xt SELECT k, 0 FROM xa UNION ALL SELECT k, (SELECT xs()) FROM xb; }
step stablexid { INSERT INTO xt SELECT k, 0 FROM xa UNION ALL SELECT k, (SELECT xi())::int FROM xb; }
step direct { INSERT INTO xt SELECT k, 0 FROM xa UNION ALL SELECT k, xn() FROM xb; }
step immutable { INSERT INTO xt SELECT k, 0 FROM xa UNION ALL SELECT k, (SELECT xk(k) FROM xa) FROM xb; }
step armlimit { INSERT INTO xt SELECT k, 0 FROM xa UNION ALL (SELECT k, (SELECT xn()) FROM xb ORDER BY k LIMIT 1); }
step matcte { WITH q AS MATERIALIZED (SELECT xn() v) INSERT INTO xt SELECT k, 0 FROM xa UNION ALL SELECT xb.k, q.v FROM xb, q; }
step insub { INSERT INTO xt SELECT k, 0 FROM xa UNION ALL SELECT k, 5 FROM xb WHERE 1 IN (SELECT xn()); }
step wrapped { INSERT INTO xt SELECT k, v FROM (SELECT k, 0 v FROM xa UNION ALL SELECT k, (SELECT xn()) FROM xb OFFSET 0) s; }
step above { INSERT INTO xt SELECT k, (SELECT xn()) FROM (SELECT k FROM xa UNION ALL SELECT k FROM xb) s; }
step jsontable { INSERT INTO xt SELECT k, 0 FROM xa UNION ALL SELECT k, (SELECT v FROM json_table('1', '$' COLUMNS (v int PATH '$')) j) FROM xb; }
step xmltable { INSERT INTO xt SELECT k, 0 FROM xa UNION ALL SELECT k, (SELECT v FROM xmltable('/r' PASSING XMLPARSE(DOCUMENT '<r>7</r>') COLUMNS v int PATH '.') x) FROM xb; }
step plainsub { INSERT INTO xt SELECT k, 0 FROM xa UNION ALL SELECT k, (SELECT max(k) FROM xa) FROM xb; }
step setabove { UPDATE xu SET b = (SELECT pg_current_xact_id_if_assigned() IS NULL) FROM (SELECT k FROM xa UNION ALL SELECT k FROM xb) s WHERE s.k = xu.k; }
# the InitPlan on a scan in an arm, under a LIMIT, in a subquery, below a second InitPlan, and one more in ON CONFLICT's SET
step limited { INSERT INTO xt SELECT k, 0 FROM xa UNION ALL SELECT k, (SELECT xn()) FROM xb LIMIT 5; }
step inner { INSERT INTO xt SELECT k, v FROM (SELECT k, 0 AS v FROM xa UNION ALL SELECT k, (SELECT xn()) FROM xb LIMIT 5) s WHERE k > 0; }
step both { INSERT INTO xt SELECT k, v FROM xa, LATERAL (SELECT (SELECT xn()) AS v OFFSET 0) l UNION ALL SELECT k, v FROM xb, LATERAL (SELECT (SELECT xn()) AS v OFFSET 0) l; }
step shared { INSERT INTO xt SELECT s.k, s.v FROM (SELECT (SELECT xn()) AS n OFFSET 0) o, LATERAL (SELECT k, 0 AS v FROM xa UNION ALL SELECT k, o.n FROM xb UNION ALL SELECT k + 10, o.n FROM xb) s; }
step chain { INSERT INTO xt SELECT k, 0 FROM xa UNION ALL SELECT k, (SELECT k + (SELECT xn()) FROM xa) FROM xb; }
step conflictset { INSERT INTO xv SELECT k, 0 FROM xa UNION ALL SELECT k, (SELECT xn2()) FROM xb ON CONFLICT (k) DO UPDATE SET v = (SELECT xn2()); }
# the InitPlan above the union (on the write, a LIMIT, a subquery's Append), its value read by a condition pushed into the arms:
# the first arm's row does not ask, the second's does after the first is written; by two arms, and through a second InitPlan
step onwrite { INSERT INTO xt SELECT k, 0 FROM (SELECT k FROM xa UNION ALL SELECT k FROM xb) s WHERE k = 1 OR (SELECT xn()) = 1; }
step onlimit { INSERT INTO xt SELECT k, 0 FROM (SELECT k FROM xa UNION ALL SELECT k FROM xb) s WHERE k = 1 OR (SELECT xn()) = 1 LIMIT 5; }
step onappend { INSERT INTO xt SELECT k, 0 FROM (SELECT k FROM (SELECT k FROM xa UNION ALL SELECT k FROM xb) s WHERE k = 1 OR (SELECT xn()) = 1 OFFSET 0) z; }
step threearms { INSERT INTO xt SELECT k, 0 FROM (SELECT k FROM xa UNION ALL SELECT k FROM xb UNION ALL SELECT k + 10 FROM xb) s WHERE k = 1 OR (SELECT xn()) = 1 LIMIT 5; }
step chainabove { INSERT INTO xt SELECT k, 0 FROM (SELECT k FROM xa UNION ALL SELECT k FROM xb) s WHERE k = 1 OR (SELECT count(*) FROM xa WHERE (SELECT xn()) = 1) = 1 LIMIT 5; }
step conflictabove { INSERT INTO xv SELECT k, 0 FROM (SELECT k FROM xa UNION ALL SELECT k FROM xb) s WHERE k = 1 OR (SELECT xn2()) = 1 LIMIT 5 ON CONFLICT (k) DO UPDATE SET v = (SELECT xn2()); }
# hidden in a CTE, behind a lateral join; asked by every arm or not; calls that see nothing of the write
step hidden { WITH q AS MATERIALIZED (SELECT (SELECT xn()) v) INSERT INTO xt SELECT k, 0 FROM xa UNION ALL SELECT 2, v FROM q; }
step hiddenown { INSERT INTO xt WITH q AS MATERIALIZED (SELECT (SELECT xn()) v) SELECT k, 0 FROM xa UNION ALL SELECT 2, v FROM q; }
step lateral { INSERT INTO xt SELECT s.k, 0 FROM xa, LATERAL (SELECT max(k) k FROM xa a WHERE a.k >= xa.k UNION ALL SELECT max(k) FROM xb b WHERE b.k >= xa.k) s WHERE s.k = 1 OR (SELECT xn()) = 1; }
step tenant { INSERT INTO xt SELECT v.k, 0 FROM (SELECT k FROM xa UNION ALL SELECT k FROM xb) v WHERE v.k >= (SELECT ten()); }
step tenantempty { INSERT INTO xt SELECT v.k, 0 FROM (SELECT k FROM xe UNION ALL SELECT k FROM xa UNION ALL SELECT k FROM xb) v WHERE v.k >= (SELECT ten()); }
step tenantvolatile { INSERT INTO xt SELECT v.k, (SELECT xn()) FROM (SELECT k FROM xa UNION ALL SELECT k FROM xb) v WHERE v.k > (SELECT xn()); }
step tenantjoin { INSERT INTO xt SELECT v.k, 0 FROM (SELECT xa.k FROM xa JOIN xb ON xb.k > xa.k UNION ALL SELECT k FROM xb) v WHERE v.k >= (SELECT ten()); }
step tenantcte { WITH q AS MATERIALIZED (SELECT k FROM xa WHERE k >= (SELECT ten())) INSERT INTO xt SELECT k, 0 FROM q UNION ALL SELECT k + 10, 0 FROM q; }
step tenantdelete { WITH d AS (DELETE FROM xb RETURNING k) INSERT INTO xt SELECT v.k, 0 FROM (SELECT k FROM xa UNION ALL SELECT k FROM d) v WHERE v.k >= (SELECT ten()); }
step secondarm { INSERT INTO xt SELECT k, 0 FROM xa UNION ALL SELECT k, 0 FROM xb WHERE k >= (SELECT ten()); }
step firstarm { INSERT INTO xt SELECT k, 0 FROM xa WHERE k > (SELECT xn()) UNION ALL SELECT k, 0 FROM xb; }
step casearm { INSERT INTO xt SELECT v.k, 0 FROM (SELECT k FROM xa UNION ALL SELECT k FROM xb) v WHERE CASE WHEN v.k = 1 THEN true ELSE (SELECT xn()) = 1 END; }
step coalesced { INSERT INTO xt SELECT v.k, coalesce(v.n, (SELECT xn())) FROM (SELECT k, 0 AS n FROM xa UNION ALL SELECT k, NULL FROM xb) v; }
step emptyagg { INSERT INTO xt SELECT v.k, 0 FROM (SELECT count(*)::int AS k FROM xe WHERE k >= (SELECT xn()) UNION ALL SELECT k FROM xb WHERE k > (SELECT xn())) v; }
step immutnow { INSERT INTO xt SELECT k, 0 FROM xa UNION ALL SELECT k, (SELECT xk(1) + (now() IS NULL)::int) FROM xb; }
step uuid { INSERT INTO xt SELECT k, 0 FROM xa UNION ALL SELECT k, (SELECT length(gen_random_uuid()::text)) FROM xb; }
step clock { INSERT INTO xt SELECT k, 0 FROM xa UNION ALL SELECT k, (SELECT (clock_timestamp() IS NULL)::int) FROM xb; }
# an InitPlan run again for each outer row
step perrow { INSERT INTO xo SELECT xa.k, l.b FROM xa, LATERAL (SELECT (SELECT pg_current_xact_id_if_assigned() IS NULL WHERE xa.k > 0) AS b OFFSET 0) l UNION ALL SELECT k, false FROM xb; }
step perrowmany { INSERT INTO xo SELECT g.k, l.b FROM generate_series(1, 3) g(k), LATERAL (SELECT (SELECT pg_current_xact_id_if_assigned() IS NULL WHERE g.k > 0) AS b OFFSET 0) l UNION ALL SELECT k + 10, false FROM xb; }
step perrowfn { INSERT INTO xt SELECT g.k, l.n FROM generate_series(1, 3) g(k), LATERAL (SELECT (SELECT xn() WHERE g.k > 0) AS n OFFSET 0) l UNION ALL SELECT k + 10, -1 FROM xb; }
step vrows { SELECT * FROM xv ORDER BY k; }
step trows { SELECT * FROM xt ORDER BY k; SELECT * FROM xu ORDER BY k; }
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
permutation volatile trows
permutation stable trows
permutation stablexid trows
permutation direct trows
permutation immutable trows
permutation armlimit trows
permutation matcte trows
permutation insub trows
permutation wrapped trows
permutation above trows
permutation jsontable trows
permutation xmltable trows
permutation plainsub trows
permutation setabove trows
permutation limited trows
permutation inner trows
permutation both trows
permutation shared trows
permutation chain trows
permutation conflictset vrows
permutation onwrite trows
permutation onlimit trows
permutation onappend trows
permutation threearms trows
permutation chainabove trows
permutation conflictabove vrows
permutation hidden trows
permutation hiddenown trows
permutation lateral trows
permutation tenant trows
permutation tenantempty trows
permutation tenantvolatile trows
permutation tenantjoin trows
permutation tenantcte trows
permutation tenantdelete trows
permutation secondarm trows
permutation firstarm trows
permutation casearm trows
permutation coalesced trows
permutation emptyagg trows
permutation immutnow trows
permutation uuid trows
permutation clock trows
permutation perrow rows
permutation perrowmany rows
permutation perrowfn trows
