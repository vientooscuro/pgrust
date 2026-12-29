# Two writes of one statement whose triggers and functions show nothing of the order they run in (a trigger that sets
# updated_at, a function that computes): served as PostgreSQL answers. The proof reads the function's body (hosts
# order_sight.rs); the n-steps hold bodies it must not take: a cast, an operator and an overload that run a function which
# reads a table, functional notation, a function that calls itself through another, a body nested past any sane depth. Those
# are refused (0A000) or right, never another answer; a function replaced later is asked again.
setup
{
  CREATE TABLE ba(id serial PRIMARY KEY, v text, updated_at timestamptz); CREATE TABLE bb(id int PRIMARY KEY, v text, updated_at timestamptz);
  CREATE TABLE bt(id int PRIMARY KEY, owner int); CREATE TABLE bl(n int); CREATE TABLE bp(id int, v text) PARTITION BY RANGE (id);
  CREATE TABLE bp0 PARTITION OF bp FOR VALUES FROM (0) TO (10); CREATE TABLE bp1 PARTITION OF bp FOR VALUES FROM (10) TO (20);
  CREATE FUNCTION btouch() RETURNS trigger LANGUAGE plpgsql AS 'BEGIN NEW.updated_at := now(); RETURN NEW; END';
  CREATE FUNCTION bnorm() RETURNS trigger LANGUAGE plpgsql AS 'BEGIN IF NEW.v IS NULL THEN RAISE EXCEPTION ''no v''; ELSIF TG_OP = ''INSERT'' THEN NEW.v := lower(trim(NEW.v)); END IF; RETURN NEW; END';
  CREATE TRIGGER t1 BEFORE INSERT OR UPDATE ON ba FOR EACH ROW EXECUTE FUNCTION btouch(); CREATE TRIGGER t2 BEFORE INSERT OR UPDATE ON ba FOR EACH ROW EXECUTE FUNCTION bnorm();
  CREATE TRIGGER t1 BEFORE INSERT OR UPDATE ON bb FOR EACH ROW EXECUTE FUNCTION btouch(); CREATE TRIGGER t1 BEFORE INSERT OR UPDATE ON bp FOR EACH ROW EXECUTE FUNCTION bnorm();
  CREATE FUNCTION buid() RETURNS int LANGUAGE plpgsql STABLE AS 'BEGIN RETURN 1; END'; CREATE FUNCTION bslug(t text) RETURNS text LANGUAGE plpgsql IMMUTABLE AS 'BEGIN RETURN lower($1); END';
  INSERT INTO bb(id, v) SELECT g, 'B' || g FROM generate_series(1, 5) g; INSERT INTO bt SELECT g, g % 2 FROM generate_series(1, 6) g; INSERT INTO bp SELECT g, 'P' || g FROM generate_series(1, 19, 6) g;
  CREATE TYPE bmood AS ENUM ('sad', 'ok'); CREATE FUNCTION bcount() RETURNS int LANGUAGE sql AS 'SELECT count(*)::int FROM ba';
  CREATE FUNCTION bmood_int(bmood) RETURNS int LANGUAGE sql AS 'SELECT bcount()'; CREATE CAST (bmood AS int) WITH FUNCTION bmood_int(bmood) AS ASSIGNMENT;
  CREATE FUNCTION bmood_add(bmood, int) RETURNS int LANGUAGE sql AS 'SELECT bcount()'; CREATE OPERATOR + (LEFTARG = bmood, RIGHTARG = int, FUNCTION = bmood_add);
  CREATE FUNCTION abs(bmood) RETURNS int LANGUAGE sql AS 'SELECT bcount()';
  CREATE FUNCTION seen(bt) RETURNS int LANGUAGE sql AS 'SELECT bcount()';
  CREATE FUNCTION ncast() RETURNS int LANGUAGE plpgsql AS 'DECLARE m bmood := ''ok''; BEGIN RETURN m; END';
  CREATE FUNCTION ncastx() RETURNS int LANGUAGE plpgsql AS 'BEGIN RETURN ''ok''::bmood::int; END';
  CREATE FUNCTION noper() RETURNS int LANGUAGE plpgsql AS 'DECLARE m bmood := ''ok''; BEGIN RETURN m + 1; END';
  CREATE FUNCTION nover() RETURNS int LANGUAGE plpgsql AS 'DECLARE m bmood := ''ok''; BEGIN RETURN abs(m); END';
  CREATE FUNCTION nnote(x bt) RETURNS int LANGUAGE sql AS 'SELECT x.seen';
  CREATE FUNCTION nping(i int) RETURNS int LANGUAGE sql AS 'SELECT 1'; CREATE FUNCTION npong(i int) RETURNS int LANGUAGE plpgsql AS 'BEGIN IF i <= 0 THEN RETURN 0; END IF; RETURN nping(i - 1); END';
  CREATE OR REPLACE FUNCTION nping(i int) RETURNS int LANGUAGE plpgsql AS 'BEGIN IF i <= 0 THEN RETURN 0; END IF; RETURN npong(i - 1); END';
  SET check_function_bodies = off;
  DO 'BEGIN EXECUTE format(''CREATE FUNCTION ndeep() RETURNS int LANGUAGE plpgsql AS %L'', ''BEGIN '' || repeat(''IF true THEN '', 2000) || ''NULL; '' || repeat(''END IF; '', 2000) || ''RETURN 1; END''); END';
  RESET check_function_bodies;
}
teardown { DROP TABLE ba, bb, bl, bp; DROP CAST (bmood AS int); DROP OPERATOR + (bmood, int); DROP FUNCTION nnote(bt), seen(bt), ncast(), ncastx(), noper(), nover(), nping(int), npong(int), ndeep(), bmood_int(bmood), bmood_add(bmood, int), abs(bmood), bcount(), buid(), bslug(text), btouch(), bnorm(); DROP TYPE bmood; DROP TABLE bt; }
session s1
step a1 { WITH i AS (INSERT INTO ba(v) VALUES ('X') RETURNING id), u AS (UPDATE bb SET v = 'c' WHERE id = 3) SELECT id > 0 FROM i; }
step a2 { WITH i AS (INSERT INTO ba(v) VALUES ('Y') RETURNING id) SELECT count(*) FROM bt WHERE owner = (SELECT buid()); }
step a3 { WITH s AS MATERIALIZED (SELECT bslug(v) v FROM bb), i AS (INSERT INTO ba(v) SELECT v FROM s RETURNING id) SELECT (SELECT count(*) FROM s), (SELECT count(*) FROM i); }
step a4 { WITH x AS (INSERT INTO ba(v) VALUES ('W') RETURNING id), y AS (UPDATE bb SET v = 'd' WHERE id = 2 RETURNING id) SELECT (SELECT id > 0 FROM x), (SELECT id FROM y); }
step a5 { WITH u AS (UPDATE bb SET v = 'q' WHERE id = 6 RETURNING id) INSERT INTO ba(v) SELECT 'z' WHERE NOT EXISTS (SELECT 1 FROM u); }
step a6 { WITH u AS (UPDATE bp SET v = v || '!' WHERE id > 5 RETURNING id), i AS (INSERT INTO ba(v) VALUES ('p')) SELECT count(*) FROM u; }
step a7 { WITH m AS (MERGE INTO bb USING bt ON bb.id = bt.id WHEN MATCHED AND bt.id = 1 THEN UPDATE SET v = 'm' WHEN NOT MATCHED THEN INSERT (id, v) VALUES (bt.id, 'n') RETURNING bb.id), i AS (INSERT INTO ba(v) VALUES ('M')) SELECT count(*) FROM m; }
step a8 { WITH o AS (INSERT INTO bb(id, v) VALUES (1, 'o'), (8, 'o') ON CONFLICT (id) DO UPDATE SET v = excluded.v || 'u' RETURNING id), i AS (INSERT INTO ba(v) VALUES ('O') RETURNING id) SELECT (SELECT count(*) FROM o), (SELECT count(*) FROM i); }
step a9 { WITH u AS (UPDATE bb SET v = 'j' WHERE id < 3 RETURNING id), i AS (INSERT INTO ba(v) VALUES ('J')) SELECT u.id, bt.owner FROM u JOIN bt USING (id) ORDER BY 1; }
step a10 { WITH d AS (DELETE FROM bb WHERE id = 5 RETURNING id, v) INSERT INTO ba(v) SELECT v FROM d; }
step rows { SELECT id, v, updated_at IS NOT NULL t FROM ba ORDER BY id; SELECT id, v, updated_at IS NOT NULL t FROM bb ORDER BY id; SELECT * FROM bp ORDER BY id; }
step ncast { WITH i AS (INSERT INTO ba(v) VALUES ('1') RETURNING id), j AS (INSERT INTO bl SELECT ncast()) SELECT 1; }
step ncastx { WITH i AS (INSERT INTO ba(v) VALUES ('2')) INSERT INTO bl SELECT ncastx(); }
step noper { WITH i AS (INSERT INTO ba(v) VALUES ('3')) INSERT INTO bl SELECT noper(); }
step nover { WITH i AS (INSERT INTO ba(v) VALUES ('4')) INSERT INTO bl SELECT nover(); }
step nnote { WITH i AS (INSERT INTO ba(v) VALUES ('5')) INSERT INTO bl SELECT nnote(bt) FROM bt WHERE id = 1; }
step nrec { WITH i AS (INSERT INTO ba(v) VALUES ('6')) INSERT INTO bl SELECT nping(9); }
step ndeep { WITH i AS (INSERT INTO ba(v) VALUES ('7')) INSERT INTO bl SELECT ndeep(); }
step alive { SELECT 1; }
step prep { PREPARE p AS WITH i AS (INSERT INTO ba(v) VALUES ('8')) INSERT INTO bl SELECT buid(); EXECUTE p; EXECUTE p; }
step swap { CREATE OR REPLACE FUNCTION buid() RETURNS int LANGUAGE plpgsql STABLE AS 'BEGIN RETURN bcount(); END'; }
step swaptrig { CREATE OR REPLACE FUNCTION btouch() RETURNS trigger LANGUAGE plpgsql AS 'BEGIN NEW.v := NEW.v || bcount(); RETURN NEW; END'; }
step exec { EXECUTE p; }
step log { SELECT * FROM bl; }
permutation a1 a2 a3 a4 a5 a6 a7 a8 a9 a10 rows
permutation ncast alive log
permutation ncastx alive log
permutation noper alive log
permutation nover alive log
permutation nnote alive log
permutation nrec alive log
permutation ndeep alive log
permutation prep swap exec log
permutation prep swaptrig exec a1 rows
