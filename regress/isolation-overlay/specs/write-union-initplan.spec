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
  CREATE FUNCTION tens() RETURNS int LANGUAGE plpgsql STABLE SECURITY DEFINER AS 'BEGIN RETURN (SELECT min(k) FROM xa); END';
  CREATE TABLE xs2(id serial, k int CHECK (k > 0), v bigint); CREATE FUNCTION xn3() RETURNS bigint LANGUAGE plpgsql VOLATILE AS 'BEGIN RETURN (SELECT count(*) FROM xs2); END';
  CREATE TABLE xs3(k int, v bigint); CREATE FUNCTION xn4() RETURNS bigint LANGUAGE plpgsql VOLATILE AS 'BEGIN RETURN (SELECT count(*) FROM xs3); END';
  CREATE FUNCTION xtr() RETURNS trigger LANGUAGE plpgsql AS 'BEGIN INSERT INTO xt SELECT count(*), sum(k * 10 + v) FROM n; RETURN NULL; END';
  CREATE TRIGGER tr AFTER INSERT ON xs3 REFERENCING NEW TABLE AS n FOR EACH STATEMENT EXECUTE FUNCTION xtr();
  CREATE SEQUENCE xq; CREATE TABLE xs4(id bigint DEFAULT nextval('xq'), k int, v bigint); CREATE FUNCTION xn5() RETURNS bigint LANGUAGE plpgsql VOLATILE AS 'BEGIN RETURN (SELECT count(*) FROM xs4); END';
  CREATE FUNCTION xset() RETURNS trigger LANGUAGE plpgsql AS 'BEGIN PERFORM set_config(''xx.t'', ''2'', true); RETURN NEW; END'; CREATE FUNCTION xstamp() RETURNS trigger LANGUAGE plpgsql AS 'BEGIN NEW.v := 9; RETURN NEW; END';
  CREATE TABLE xw(k int, v bigint); CREATE TRIGGER t BEFORE INSERT ON xw FOR EACH ROW EXECUTE FUNCTION xset(); CREATE TABLE xy(k int, v bigint); CREATE TRIGGER t BEFORE INSERT ON xy FOR EACH ROW EXECUTE FUNCTION xstamp();
  CREATE FUNCTION xrole() RETURNS trigger LANGUAGE plpgsql AS 'BEGIN PERFORM set_config(''role'', ''regress_union'', true); RETURN NEW; END'; CREATE TABLE xrolet(k int, v text); CREATE TRIGGER t BEFORE INSERT ON xrolet FOR EACH ROW EXECUTE FUNCTION xrole(); CREATE FUNCTION xdate() RETURNS trigger LANGUAGE plpgsql AS 'BEGIN PERFORM set_config(''datestyle'', ''German'', true); RETURN NEW; END'; CREATE TABLE xdatet(k int, v text); CREATE TRIGGER t BEFORE INSERT ON xdatet FOR EACH ROW EXECUTE FUNCTION xdate();
  CREATE FUNCTION xzone() RETURNS trigger LANGUAGE plpgsql AS 'BEGIN PERFORM set_config(''timezone'', ''Asia/Tokyo'', true); RETURN NEW; END'; CREATE TABLE xzonet(k int, v text); CREATE TRIGGER t BEFORE INSERT ON xzonet FOR EACH ROW EXECUTE FUNCTION xzone(); CREATE FUNCTION xfloat() RETURNS trigger LANGUAGE plpgsql AS 'BEGIN PERFORM set_config(''extra_float_digits'', ''0'', true); RETURN NEW; END'; CREATE TABLE xfloatt(k int, v text); CREATE TRIGGER t BEFORE INSERT ON xfloatt FOR EACH ROW EXECUTE FUNCTION xfloat();
  CREATE FUNCTION xquote() RETURNS trigger LANGUAGE plpgsql AS 'BEGIN PERFORM set_config(''quote_all_identifiers'', ''on'', true); RETURN NEW; END'; CREATE TABLE xquotet(k int, v text); CREATE TRIGGER t BEFORE INSERT ON xquotet FOR EACH ROW EXECUTE FUNCTION xquote(); CREATE FUNCTION xage() RETURNS trigger LANGUAGE plpgsql AS 'BEGIN PERFORM set_config(''timezone'', ''Europe/Berlin'', true); RETURN NEW; END'; CREATE TABLE xaget(k int, v interval); CREATE TRIGGER t BEFORE INSERT ON xaget FOR EACH ROW EXECUTE FUNCTION xage();
  CREATE FUNCTION xdmy() RETURNS trigger LANGUAGE plpgsql AS 'BEGIN PERFORM set_config(''datestyle'', ''ISO, DMY'', true); RETURN NEW; END'; CREATE TABLE xdmyt(k int, v date); CREATE TRIGGER t BEFORE INSERT ON xdmyt FOR EACH ROW EXECUTE FUNCTION xdmy(); CREATE FUNCTION xbs() RETURNS trigger LANGUAGE plpgsql AS 'BEGIN PERFORM set_config(''xx.t'', ''2'', true); RETURN NULL; END'; CREATE TABLE xbst(k int, v int); CREATE TRIGGER t BEFORE INSERT ON xbst FOR EACH STATEMENT EXECUTE FUNCTION xbs();
  CREATE FUNCTION xpath() RETURNS trigger LANGUAGE plpgsql SET search_path = public AS 'BEGIN NEW.u := now(); RETURN NEW; END'; CREATE TABLE xpatht(k int, v text, u timestamptz); CREATE TRIGGER t BEFORE INSERT ON xpatht FOR EACH ROW EXECUTE FUNCTION xpath();
  CREATE TABLE xup(k int PRIMARY KEY, v text); INSERT INTO xup VALUES (1, ''), (2, ''); CREATE TABLE xpd(k int, d date) PARTITION BY RANGE (k); CREATE TABLE xpd1 PARTITION OF xpd FOR VALUES FROM (0) TO (2); CREATE TABLE xpd2 PARTITION OF xpd FOR VALUES FROM (2) TO (9); INSERT INTO xpd VALUES (1, '2020-01-01'), (2, '2020-01-02'); CREATE TABLE xday(d date, n bigint);
  CREATE SCHEMA xops; CREATE FUNCTION xops.ge(int, int) RETURNS boolean LANGUAGE plpgsql VOLATILE AS 'BEGIN PERFORM set_config(''xx.t'', ''2'', true); RETURN $1 OPERATOR(pg_catalog.>=) $2; END'; CREATE OPERATOR xops.>= (LEFTARG = int, RIGHTARG = int, FUNCTION = xops.ge); CREATE FUNCTION xops.eq(int, int) RETURNS boolean LANGUAGE plpgsql VOLATILE AS 'BEGIN PERFORM set_config(''xx.t'', ''2'', true); RETURN $1 OPERATOR(pg_catalog.=) $2; END'; CREATE OPERATOR xops.= (LEFTARG = int, RIGHTARG = int, FUNCTION = xops.eq);
  CREATE FUNCTION xbetween() RETURNS trigger LANGUAGE plpgsql SET search_path = xops, pg_catalog AS 'BEGIN IF NEW.k BETWEEN 0 AND 9 THEN NEW.v := 7; END IF; RETURN NEW; END'; CREATE TABLE xbetweent(k int, v bigint); CREATE TRIGGER t BEFORE INSERT ON xbetweent FOR EACH ROW EXECUTE FUNCTION xbetween(); CREATE FUNCTION xcase() RETURNS trigger LANGUAGE plpgsql SET search_path = xops, pg_catalog AS 'BEGIN NEW.v := CASE NEW.k WHEN 1 THEN 7 ELSE 8 END; RETURN NEW; END'; CREATE TABLE xcaset(k int, v bigint); CREATE TRIGGER t BEFORE INSERT ON xcaset FOR EACH ROW EXECUTE FUNCTION xcase();
  CREATE ROLE regress_union; GRANT ALL ON xrolet, xb TO regress_union; CREATE TABLE xd(k int, d date, z timestamptz, f float8); INSERT INTO xd VALUES (2, '2020-01-31', '2020-01-31 12:00+00', 0.1::float8 + 0.2::float8); CREATE DOMAIN xdom AS int CHECK (VALUE > current_setting('xx.t')::int);
  CREATE TABLE xz(k int, v bigint) PARTITION BY RANGE (k); CREATE TABLE xz1 PARTITION OF xz FOR VALUES FROM (0) TO (99); CREATE TRIGGER t BEFORE INSERT ON xz1 FOR EACH ROW EXECUTE FUNCTION xset();
  CREATE TABLE xp(k int, v bigint) PARTITION BY RANGE (k); CREATE TABLE xp1 PARTITION OF xp FOR VALUES FROM (0) TO (2); CREATE TABLE xp2 PARTITION OF xp FOR VALUES FROM (2) TO (99);
  INSERT INTO xa VALUES (1); INSERT INTO xb VALUES (2); INSERT INTO xu VALUES (1, NULL), (2, NULL);
}
teardown { DROP TABLE xbetweent, xcaset, xquotet, xaget, xdmyt, xbst, xpatht, xup, xpd, xday, xa, xb, xo, xu, xc, xt, xv, xe, xs2, xrolet, xdatet, xzonet, xfloatt, xd, xs3, xs4, xw, xy, xz, xp; DROP SEQUENCE xq; DROP ROLE regress_union; DROP DOMAIN xdom; DROP FUNCTION xbetween(), xcase(); DROP OPERATOR xops.>= (int, int); DROP OPERATOR xops.= (int, int); DROP FUNCTION xops.ge(int, int), xops.eq(int, int); DROP SCHEMA xops; DROP FUNCTION xquote(), xage(), xdmy(), xbs(), xpath(), xrole(), xdate(), xzone(), xfloat(), xset(), xstamp(), xn3(), xn5(), xn4(), xtr(), ten(), tens(), xn(), xn2(), xs(), xi(), xk(int); }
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
# an InitPlan run again for each outer row; the same filter in each arm; the write's own shapes under it
step perrow { INSERT INTO xo SELECT xa.k, l.b FROM xa, LATERAL (SELECT (SELECT pg_current_xact_id_if_assigned() IS NULL WHERE xa.k > 0) AS b OFFSET 0) l UNION ALL SELECT k, false FROM xb; }
step perrowmany { INSERT INTO xo SELECT g.k, l.b FROM generate_series(1, 3) g(k), LATERAL (SELECT (SELECT pg_current_xact_id_if_assigned() IS NULL WHERE g.k > 0) AS b OFFSET 0) l UNION ALL SELECT k + 10, false FROM xb; }
step perrowfn { INSERT INTO xt SELECT g.k, l.n FROM generate_series(1, 3) g(k), LATERAL (SELECT (SELECT xn() WHERE g.k > 0) AS n OFFSET 0) l UNION ALL SELECT k + 10, -1 FROM xb; }
step eacharm { INSERT INTO xt SELECT k, 0 FROM xa WHERE k >= (SELECT tens()) UNION ALL SELECT k, 0 FROM xb WHERE k >= (SELECT tens()) RETURNING *; }
step eacharmvol { INSERT INTO xt SELECT k, (SELECT xn()) FROM xa UNION ALL SELECT k, (SELECT xn()) FROM xb UNION ALL SELECT k + 10, (SELECT xn()) FROM xb RETURNING *; }
step manyrows { INSERT INTO xt SELECT g, 0 FROM generate_series(1, 700) g UNION ALL SELECT k + 1000, (SELECT xn()) FROM xb; }
step serialarms { INSERT INTO xs2(k, v) SELECT k, 0 FROM xa UNION ALL SELECT k, (SELECT xn3()) FROM xb RETURNING id, k, v; }
step parted { INSERT INTO xp SELECT k, 0 FROM xa UNION ALL SELECT k, (SELECT count(*) FROM xa WHERE ten() = 1) + (SELECT xn()) FROM xb RETURNING *; }
# what a later arm fills before its first row (a sort, a group, a build, a SubPlan's set) is filled ahead of every arm
step sortedarm { INSERT INTO xt (SELECT k, (SELECT xn()) FROM xa ORDER BY k DESC LIMIT 2) UNION ALL (SELECT k, (SELECT xn()) FROM xb ORDER BY k DESC LIMIT 2); }
step grouparm { INSERT INTO xt SELECT k, 0 FROM xa UNION ALL SELECT k, count(*) FROM xb WHERE (SELECT xn()) > 0 GROUP BY k; }
step buildarm { INSERT INTO xt SELECT k, 0 FROM xa UNION ALL SELECT x.k, y.n FROM xb x LEFT JOIN (SELECT k, (SELECT xn()) AS n FROM xb OFFSET 0) y ON y.k = x.k; }
step hashedarm { INSERT INTO xt SELECT k, 0 FROM xa UNION ALL SELECT k, 1 FROM xb WHERE k NOT IN (SELECT k + xn() FROM xb); }
step joinarm { INSERT INTO xt SELECT k, 0 FROM xa UNION ALL SELECT x.k, (SELECT xn()) FROM xb x JOIN xu y ON y.k = x.k; }
step countarm { INSERT INTO xt SELECT k, 0 FROM xa UNION ALL SELECT k, 1 FROM (SELECT k FROM xb ORDER BY -k LIMIT (SELECT xn())) s; }
# rows of two arms in one conflict, a transition table over all arms' rows, their count
step gatearm { INSERT INTO xt SELECT k, 0 FROM xa UNION ALL SELECT k, 1 FROM (SELECT k FROM xb ORDER BY -k OFFSET 0) s WHERE (SELECT xn()) = 1; }
step aggcall { INSERT INTO xt SELECT k, 0 FROM xa UNION ALL SELECT k, (SELECT xn()) FROM xb UNION ALL SELECT 30, max(xn()) FROM xb; }
step countcte { WITH w AS (INSERT INTO xt SELECT k, 0 FROM xa UNION ALL SELECT k, 1 FROM (SELECT k FROM xb ORDER BY -k LIMIT (SELECT xn())) s RETURNING k, v) SELECT * FROM w ORDER BY k; }
step countxid { INSERT INTO xt SELECT k, 0 FROM xa UNION ALL SELECT k, 1 FROM (SELECT k FROM xb ORDER BY -k LIMIT (SELECT CASE WHEN pg_current_xact_id_if_assigned() IS NULL THEN 0 ELSE 1 END)) s; }
step hashedxid { INSERT INTO xt SELECT k, 0 FROM xa UNION ALL SELECT k, 1 FROM xb WHERE k NOT IN (SELECT CASE WHEN pg_current_xact_id_if_assigned() IS NULL THEN 2 ELSE 99 END FROM xb); }
step skiparms { INSERT INTO xv SELECT k, (SELECT xn2()) FROM xa UNION ALL SELECT k - 1, (SELECT xn2()) FROM xb ON CONFLICT (k) DO NOTHING RETURNING *; }
step twicearms { INSERT INTO xv SELECT k, (SELECT xn2()) FROM xa UNION ALL SELECT k - 1, (SELECT xn2()) FROM xb ON CONFLICT (k) DO UPDATE SET v = 7 RETURNING *; }
step upsertarms { INSERT INTO xu SELECT k, (SELECT xi()) FROM xa UNION ALL SELECT k + 1, (SELECT xi()) FROM xb ON CONFLICT (k) DO UPDATE SET b = excluded.b RETURNING *; }
step transarms { INSERT INTO xs3 SELECT k, (SELECT xn4()) FROM xa UNION ALL SELECT k, (SELECT xn4()) FROM xb; }
step rowcount { DO 'DECLARE n int; BEGIN INSERT INTO xt SELECT k, (SELECT xn()) FROM xa UNION ALL SELECT k, (SELECT xn()) FROM xb; GET DIAGNOSTICS n = ROW_COUNT; INSERT INTO xt VALUES (100, n); END'; }
# a sequence read as a relation in the first arm, moved by the default of the rows written
step seqstate { WITH q AS MATERIALIZED (SELECT g.k, (SELECT last_value FROM xq WHERE g.k > 0) AS v FROM generate_series(1, 3) g(k)) INSERT INTO xs4(k, v) SELECT k, v FROM q UNION ALL SELECT k + 7, (SELECT xn5()) FROM xb RETURNING *; }
# a setting an arm reads, which a BEFORE ROW trigger of the target or its leaf, or RETURNING, changes; one that acts on nothing
step setarm { BEGIN; SET LOCAL xx.t = '1'; INSERT INTO xw SELECT k, 0 FROM xa WHERE k = (SELECT current_setting('xx.t')::int) UNION ALL SELECT k, 1 FROM xb WHERE k > (SELECT current_setting('xx.t')::int); SELECT * FROM xw ORDER BY k, v; COMMIT; }
step setjoin { BEGIN; SET LOCAL xx.t = '1'; INSERT INTO xw SELECT k, 0 FROM xa WHERE k = (SELECT current_setting('xx.t')::int) UNION ALL SELECT x.k, 1 FROM xb x JOIN xu y USING (k) WHERE x.k > (SELECT current_setting('xx.t')::int); SELECT * FROM xw ORDER BY k, v; COMMIT; }
step setleaf { BEGIN; SET LOCAL xx.t = '1'; INSERT INTO xz SELECT k, 0 FROM xa WHERE k = (SELECT current_setting('xx.t')::int) UNION ALL SELECT x.k, 1 FROM xb x JOIN xu y USING (k) WHERE x.k > (SELECT current_setting('xx.t')::int); SELECT * FROM xz ORDER BY k, v; COMMIT; }
step setdirect { BEGIN; SET LOCAL xx.t = '1'; INSERT INTO xw SELECT k, 0 FROM xa WHERE k = current_setting('xx.t')::int UNION ALL SELECT k, 1 FROM xb WHERE k > current_setting('xx.t')::int; SELECT * FROM xw ORDER BY k; COMMIT; }
step setreturning { BEGIN; SET LOCAL xx.t = '1'; INSERT INTO xt SELECT k, 0 FROM xa WHERE k = (SELECT current_setting('xx.t')::int) UNION ALL SELECT x.k, 1 FROM xb x JOIN xu y USING (k) WHERE x.k > (SELECT current_setting('xx.t')::int) RETURNING set_config('xx.t', '3', true); SELECT * FROM xt ORDER BY k, v; COMMIT; }
step setstamp { BEGIN; SET LOCAL xx.t = '1'; INSERT INTO xy SELECT k, 0 FROM xa WHERE k = (SELECT current_setting('xx.t')::int) UNION ALL SELECT x.k, 1 FROM xb x JOIN xu y USING (k) WHERE x.k > (SELECT current_setting('xx.t')::int); SELECT * FROM xy ORDER BY k, v; COMMIT; }
step setnone { BEGIN; SET LOCAL xx.t = '1'; INSERT INTO xt SELECT k, 0 FROM xa WHERE k = (SELECT current_setting('xx.t')::int) UNION ALL SELECT x.k, 1 FROM xb x JOIN xu y USING (k) WHERE x.k > (SELECT current_setting('xx.t')::int); SELECT * FROM xt ORDER BY k, v; COMMIT; }
step rolearm { BEGIN; INSERT INTO xrolet SELECT k, 'x' FROM xa UNION ALL SELECT k, (SELECT has_table_privilege('xa', 'SELECT'))::text FROM xb; RESET ROLE; SELECT * FROM xrolet ORDER BY k; COMMIT; }
step datearm { BEGIN; SET LOCAL timezone = 'UTC'; SET LOCAL datestyle = 'ISO, MDY'; INSERT INTO xdatet SELECT k, 'x' FROM xa UNION ALL SELECT k, d::text FROM xd; SELECT * FROM xdatet ORDER BY k; COMMIT; }
step zonearm { BEGIN; SET LOCAL timezone = 'UTC'; SET LOCAL datestyle = 'ISO, MDY'; INSERT INTO xzonet SELECT k, 'x' FROM xa UNION ALL SELECT k, z::text FROM xd; SELECT * FROM xzonet ORDER BY k; COMMIT; }
step zonecast { BEGIN; SET LOCAL timezone = 'UTC'; SET LOCAL datestyle = 'ISO, MDY'; INSERT INTO xzonet SELECT k, 'x' FROM xa UNION ALL SELECT k, extract(epoch FROM (d::text || ' 00:00')::timestamptz)::text FROM xd; SELECT * FROM xzonet ORDER BY k; COMMIT; }
step floatarm { BEGIN; SET LOCAL timezone = 'UTC'; SET LOCAL datestyle = 'ISO, MDY'; INSERT INTO xfloatt SELECT k, 'x' FROM xa UNION ALL SELECT k, f::text FROM xd; SELECT * FROM xfloatt ORDER BY k; COMMIT; }
step domainarm { BEGIN; SET LOCAL xx.t = '1'; INSERT INTO xw SELECT k, 0 FROM xa UNION ALL SELECT k, k::xdom FROM xb; SELECT * FROM xw ORDER BY k; COMMIT; }
step dateplain { BEGIN; SET LOCAL timezone = 'UTC'; SET LOCAL datestyle = 'ISO, MDY'; INSERT INTO xt(k, v) SELECT k, 0 FROM xa UNION ALL SELECT k, length(d::text || z::text || f::text) FROM xd; SELECT * FROM xt ORDER BY k; COMMIT; }
step quotearm { BEGIN; SET LOCAL timezone = 'UTC'; SET LOCAL datestyle = 'ISO, MDY'; INSERT INTO xquotet SELECT k, 'x' FROM xa UNION ALL SELECT k, quote_ident('n' || k) FROM xb; SELECT * FROM xquotet ORDER BY k; COMMIT; }
step agearm { BEGIN; SET LOCAL timezone = 'UTC'; SET LOCAL datestyle = 'ISO, MDY'; INSERT INTO xaget SELECT k, interval '0' FROM xa UNION ALL SELECT k, age(z + interval '152 days', z) FROM xd; SELECT * FROM xaget ORDER BY k; COMMIT; }
step xmlarm { BEGIN; SET LOCAL timezone = 'UTC'; SET LOCAL datestyle = 'ISO, MDY'; INSERT INTO xdmyt SELECT k, date '2026-01-01' FROM xa UNION ALL SELECT 2, t.d FROM xmltable('/r' PASSING ('<r><d>01/02/2026</d></r>'::xml) COLUMNS d date PATH 'd') t; SET LOCAL datestyle = 'ISO, MDY'; SELECT * FROM xdmyt ORDER BY k; COMMIT; }
step recordarm { BEGIN; SET LOCAL timezone = 'UTC'; SET LOCAL datestyle = 'ISO, MDY'; INSERT INTO xdmyt SELECT k, date '2026-01-01' FROM xa UNION ALL SELECT 2, t.d FROM json_to_record(json_build_object('d', '01/02/2026')) t(d date); SET LOCAL datestyle = 'ISO, MDY'; SELECT * FROM xdmyt ORDER BY k; COMMIT; }
# served: nothing between the write and the union, nor the target, changes a setting
step grouped { BEGIN; SET LOCAL timezone = 'UTC'; SET LOCAL datestyle = 'ISO, MDY'; INSERT INTO xday SELECT d, count(*) FROM (SELECT z::date AS d FROM xd UNION ALL SELECT (z + interval '1 day')::date FROM xd) s GROUP BY d; SELECT * FROM xday ORDER BY d; COMMIT; }
step updatefrom { BEGIN; SET LOCAL timezone = 'UTC'; SET LOCAL datestyle = 'ISO, MDY'; UPDATE xup SET v = s.v FROM (SELECT k, 'x' AS v FROM xa UNION ALL SELECT k, d::text FROM xd) s WHERE xup.k = s.k; SELECT * FROM xup ORDER BY k; COMMIT; }
step mergeinto { BEGIN; SET LOCAL timezone = 'UTC'; SET LOCAL datestyle = 'ISO, MDY'; MERGE INTO xup USING (SELECT k, 'x' AS v FROM xa UNION ALL SELECT k, d::text FROM xd) s ON xup.k = s.k WHEN MATCHED THEN UPDATE SET v = s.v; SELECT * FROM xup ORDER BY k; COMMIT; }
step partsource { BEGIN; SET LOCAL timezone = 'UTC'; SET LOCAL datestyle = 'ISO, MDY'; INSERT INTO xc SELECT p.k FROM xpd p JOIN xup USING (k) WHERE p.d <= current_date; SELECT * FROM xc ORDER BY k; COMMIT; }
# served: the target's code is proven to act on nothing, or runs once before the first arm
step stampedpath { BEGIN; SET LOCAL timezone = 'UTC'; SET LOCAL datestyle = 'ISO, MDY'; INSERT INTO xpatht SELECT k, 'x' FROM xa UNION ALL SELECT k, now()::text FROM xb; SELECT k, v = now()::text AS same, u = now() AS stamped FROM xpatht ORDER BY k; COMMIT; }
step stmttrigger { BEGIN; SET LOCAL xx.t = '1'; INSERT INTO xbst SELECT k, (SELECT current_setting('xx.t')::int) FROM xa UNION ALL SELECT k, (SELECT current_setting('xx.t')::int) FROM xb; SELECT * FROM xbst ORDER BY k; COMMIT; }
# a trigger's BETWEEN and CASE run a user's operator by the function's own search_path, whatever the caller's
step xbetweenarm { BEGIN; SET LOCAL xx.t = '1'; INSERT INTO xbetweent SELECT k, 0 FROM xa UNION ALL SELECT x.k, 1 FROM xb x JOIN xu y USING (k) WHERE x.k OPERATOR(pg_catalog.>) (SELECT current_setting('xx.t')::int); SELECT * FROM xbetweent ORDER BY k; COMMIT; }
step xbetweenarmpath { BEGIN; SET LOCAL search_path = xops, pg_catalog, public; SET LOCAL xx.t = '1'; INSERT INTO xbetweent SELECT k, 0 FROM xa UNION ALL SELECT x.k, 1 FROM xb x JOIN xu y USING (k) WHERE x.k OPERATOR(pg_catalog.>) (SELECT current_setting('xx.t')::int); SELECT * FROM xbetweent ORDER BY k; COMMIT; }
step xcasearm { BEGIN; SET LOCAL xx.t = '1'; INSERT INTO xcaset SELECT k, 0 FROM xa UNION ALL SELECT x.k, 1 FROM xb x JOIN xu y USING (k) WHERE x.k OPERATOR(pg_catalog.>) (SELECT current_setting('xx.t')::int); SELECT * FROM xcaset ORDER BY k; COMMIT; }
step xcasearmpath { BEGIN; SET LOCAL search_path = xops, pg_catalog, public; SET LOCAL xx.t = '1'; INSERT INTO xcaset SELECT k, 0 FROM xa UNION ALL SELECT x.k, 1 FROM xb x JOIN xu y USING (k) WHERE x.k OPERATOR(pg_catalog.>) (SELECT current_setting('xx.t')::int); SELECT * FROM xcaset ORDER BY k; COMMIT; }
# a join between the write and its union that acts on nothing
step updatehash { BEGIN; SET LOCAL timezone = 'UTC'; SET LOCAL datestyle = 'ISO, MDY'; SET LOCAL enable_sort = off; SET LOCAL enable_nestloop = off; UPDATE xup SET v = s.v FROM (SELECT k, 'x' AS v FROM xa UNION ALL SELECT k, d::text FROM xd) s WHERE xup.k = s.k; SELECT * FROM xup ORDER BY k; COMMIT; }
step updatenest { BEGIN; SET LOCAL timezone = 'UTC'; SET LOCAL datestyle = 'ISO, MDY'; SET LOCAL enable_mergejoin = off; SET LOCAL enable_hashjoin = off; UPDATE xup SET v = s.v FROM (SELECT k, 'x' AS v FROM xa UNION ALL SELECT k, d::text FROM xd) s WHERE xup.k = s.k; SELECT * FROM xup ORDER BY k; COMMIT; }
step undo { ROLLBACK; }
step tcount { SELECT count(*), max(v) FROM xt; }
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
permutation eacharm trows
permutation eacharmvol trows
permutation manyrows tcount
permutation serialarms trows
permutation parted trows
permutation sortedarm trows
permutation grouparm trows
permutation buildarm trows
permutation hashedarm trows
permutation joinarm trows
permutation countarm trows
permutation gatearm trows
permutation aggcall trows
permutation countcte trows
permutation countxid trows
permutation hashedxid trows
permutation skiparms vrows
permutation twicearms vrows
permutation upsertarms rows
permutation transarms trows
permutation rowcount trows
permutation seqstate
permutation setarm undo
permutation setjoin undo
permutation setleaf undo
permutation setdirect undo
permutation setreturning undo
permutation setstamp undo
permutation setnone undo
permutation rolearm undo
permutation datearm undo
permutation zonearm undo
permutation zonecast undo
permutation floatarm undo
permutation domainarm undo
permutation dateplain undo
permutation quotearm undo
permutation agearm undo
permutation xmlarm undo
permutation recordarm undo
permutation grouped undo
permutation updatefrom undo
permutation mergeinto undo
permutation partsource undo
permutation stampedpath undo
permutation stmttrigger undo
permutation xbetweenarm undo
permutation xbetweenarmpath undo
permutation xcasearm undo
permutation xcasearmpath undo
permutation updatehash undo
permutation updatenest undo
