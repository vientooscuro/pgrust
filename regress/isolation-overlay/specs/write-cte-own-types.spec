# Code of a type's own beside a writing CTE: a domain the owner's "$user" schema has and the caller's path does not, a type's own
# comparison under GREATEST, an array's and a row's equality, a sort. Each reads the table the CTE writes, from a second one
# that is joined to it or looks its rows up. Answered as
# PostgreSQL does or refused (0A000), as is a function's own number of rows logged by a CTE read first.
setup
{
  CREATE TABLE ot(id int PRIMARY KEY, v int); CREATE TABLE onr(v int, id int); CREATE TABLE ol(c bigint); INSERT INTO ot SELECT g, 0 FROM generate_series(1, 3) g;
  CREATE ROLE own_s SUPERUSER; CREATE SCHEMA own_s;
  CREATE FUNCTION own_s.ok(int) RETURNS boolean LANGUAGE plpgsql AS 'DECLARE n int; BEGIN SELECT sum(v) INTO n FROM public.ot; RETURN $1 >= 0 AND n >= 0 AND set_config(''my.seen'', n::text, false) IS NOT NULL; END';
  CREATE DOMAIN public.d AS int; CREATE DOMAIN own_s.d AS int CHECK (own_s.ok(VALUE));
  CREATE FUNCTION f(i int) RETURNS int LANGUAGE plpgsql SECURITY DEFINER AS 'BEGIN RETURN i::d; END';
  CREATE FUNCTION fc(i int) RETURNS int LANGUAGE plpgsql SECURITY DEFINER AS 'BEGIN RETURN d(i); END';
  CREATE FUNCTION fd(i int) RETURNS int LANGUAGE plpgsql SECURITY DEFINER AS 'DECLARE x d := i; BEGIN RETURN x; END';
  CREATE FUNCTION fp(i int) RETURNS int LANGUAGE plpgsql SET search_path = own_s, public AS 'BEGIN RETURN i::d; END';
  ALTER FUNCTION f(int) OWNER TO own_s; ALTER FUNCTION fc(int) OWNER TO own_s; ALTER FUNCTION fd(int) OWNER TO own_s;
  CREATE TYPE mood AS ENUM ('sad', 'ok');
  CREATE FUNCTION mood_cmp(mood, mood) RETURNS int LANGUAGE plpgsql AS 'DECLARE n int; BEGIN SELECT sum(v) INTO n FROM public.ot; PERFORM set_config(''my.seen'', n::text, false); RETURN sign(length($1::text) - length($2::text)); END';
  CREATE FUNCTION mood_eq(mood, mood) RETURNS boolean LANGUAGE plpgsql AS 'BEGIN RETURN mood_cmp($1, $2) = 0; END'; CREATE FUNCTION mood_lt(mood, mood) RETURNS boolean LANGUAGE plpgsql AS 'BEGIN RETURN mood_cmp($1, $2) < 0; END';
  CREATE FUNCTION mood_le(mood, mood) RETURNS boolean LANGUAGE plpgsql AS 'BEGIN RETURN mood_cmp($1, $2) <= 0; END'; CREATE FUNCTION mood_gt(mood, mood) RETURNS boolean LANGUAGE plpgsql AS 'BEGIN RETURN mood_cmp($1, $2) > 0; END'; CREATE FUNCTION mood_ge(mood, mood) RETURNS boolean LANGUAGE plpgsql AS 'BEGIN RETURN mood_cmp($1, $2) >= 0; END';
  CREATE OPERATOR public.= (LEFTARG = mood, RIGHTARG = mood, FUNCTION = mood_eq); CREATE OPERATOR public.< (LEFTARG = mood, RIGHTARG = mood, FUNCTION = mood_lt); CREATE OPERATOR public.<= (LEFTARG = mood, RIGHTARG = mood, FUNCTION = mood_le); CREATE OPERATOR public.> (LEFTARG = mood, RIGHTARG = mood, FUNCTION = mood_gt); CREATE OPERATOR public.>= (LEFTARG = mood, RIGHTARG = mood, FUNCTION = mood_ge);
  CREATE OPERATOR CLASS mood_ops DEFAULT FOR TYPE mood USING btree AS OPERATOR 1 public.<, OPERATOR 2 public.<=, OPERATOR 3 public.=, OPERATOR 4 public.>=, OPERATOR 5 public.>, FUNCTION 1 mood_cmp(mood, mood);
  CREATE TABLE om(a mood, b mood); INSERT INTO om VALUES ('sad', 'ok'), ('ok', 'sad');
  CREATE FUNCTION cnt_log() RETURNS bigint LANGUAGE plpgsql AS 'BEGIN RETURN (SELECT count(*) FROM ol); END';
}
teardown { DROP TABLE om, ot, onr, ol; DROP TYPE mood CASCADE; DROP FUNCTION f(int), fc(int), fd(int), fp(int), cnt_log(); DROP DOMAIN public.d; DROP SCHEMA own_s CASCADE; DROP ROLE own_s; }
session s1
setup { SELECT set_config('my.seen', '-', false); }
step cast { WITH c AS (UPDATE ot SET v = v + 5 RETURNING id), x AS (INSERT INTO onr VALUES (f(0), 1) RETURNING v) SELECT count(*) FROM c, x; }
step castr { WITH c AS (UPDATE ot SET v = v + 5 RETURNING id), x AS (INSERT INTO onr VALUES (f(0), 1) RETURNING v) SELECT count(*) FROM x WHERE v IN (SELECT id FROM c); }
step call { WITH c AS (UPDATE ot SET v = v + 5 RETURNING id), x AS (INSERT INTO onr VALUES (fc(0), 1) RETURNING v) SELECT count(*) FROM c, x; }
step callr { WITH c AS (UPDATE ot SET v = v + 5 RETURNING id), x AS (INSERT INTO onr VALUES (fc(0), 1) RETURNING v) SELECT count(*) FROM x WHERE v IN (SELECT id FROM c); }
step decl { WITH c AS (UPDATE ot SET v = v + 5 RETURNING id), x AS (INSERT INTO onr VALUES (fd(0), 1) RETURNING v) SELECT count(*) FROM c, x; }
step declr { WITH c AS (UPDATE ot SET v = v + 5 RETURNING id), x AS (INSERT INTO onr VALUES (fd(0), 1) RETURNING v) SELECT count(*) FROM x WHERE v IN (SELECT id FROM c); }
step ownpath { WITH c AS (UPDATE ot SET v = v + 5 RETURNING id), x AS (INSERT INTO onr VALUES (fp(0), 1) RETURNING v) SELECT count(*) FROM c, x; }
step ownpathr { WITH c AS (UPDATE ot SET v = v + 5 RETURNING id), x AS (INSERT INTO onr VALUES (fp(0), 1) RETURNING v) SELECT count(*) FROM x WHERE v IN (SELECT id FROM c); }
step greatest { WITH c AS (UPDATE ot SET v = v + 5 RETURNING id), x AS (INSERT INTO onr VALUES ((SELECT length(GREATEST(a, b)::text) FROM om LIMIT 1), 1) RETURNING v) SELECT count(*) FROM c, x; }
step greatestr { WITH c AS (UPDATE ot SET v = v + 5 RETURNING id), x AS (INSERT INTO onr VALUES ((SELECT length(GREATEST(a, b)::text) FROM om LIMIT 1), 1) RETURNING v) SELECT count(*) FROM x WHERE v IN (SELECT id FROM c); }
step arrays { WITH c AS (UPDATE ot SET v = v + 5 RETURNING id), x AS (INSERT INTO onr VALUES ((SELECT (ARRAY[a] = ARRAY[b])::int FROM om LIMIT 1), 1) RETURNING v) SELECT count(*) FROM c, x; }
step arraysr { WITH c AS (UPDATE ot SET v = v + 5 RETURNING id), x AS (INSERT INTO onr VALUES ((SELECT (ARRAY[a] = ARRAY[b])::int FROM om LIMIT 1), 1) RETURNING v) SELECT count(*) FROM x WHERE v IN (SELECT id FROM c); }
step rowtypes { WITH c AS (UPDATE ot SET v = v + 5 RETURNING id), x AS (INSERT INTO onr VALUES ((SELECT (om = om)::int FROM om LIMIT 1), 1) RETURNING v) SELECT count(*) FROM c, x; }
step rowtypesr { WITH c AS (UPDATE ot SET v = v + 5 RETURNING id), x AS (INSERT INTO onr VALUES ((SELECT (om = om)::int FROM om LIMIT 1), 1) RETURNING v) SELECT count(*) FROM x WHERE v IN (SELECT id FROM c); }
step sorted { WITH c AS (UPDATE ot SET v = v + 5 RETURNING id), x AS (INSERT INTO onr VALUES ((SELECT length(a::text) FROM om ORDER BY ARRAY[a] LIMIT 1), 1) RETURNING v) SELECT count(*) FROM c, x; }
step sortedr { WITH c AS (UPDATE ot SET v = v + 5 RETURNING id), x AS (INSERT INTO onr VALUES ((SELECT length(a::text) FROM om ORDER BY ARRAY[a] LIMIT 1), 1) RETURNING v) SELECT count(*) FROM x WHERE v IN (SELECT id FROM c); }
step seen { SELECT current_setting('my.seen'); SELECT * FROM ot ORDER BY id; SELECT * FROM onr ORDER BY id; }
step log { WITH r AS MATERIALIZED (SELECT cnt_log() c FROM generate_series(1, 3)), x AS (INSERT INTO ol SELECT c FROM r) SELECT 1; }
step logged { SELECT * FROM ol ORDER BY c; }
permutation cast seen
permutation castr seen
permutation call seen
permutation callr seen
permutation decl seen
permutation declr seen
permutation ownpath seen
permutation ownpathr seen
permutation greatest seen
permutation greatestr seen
permutation arrays seen
permutation arraysr seen
permutation rowtypes seen
permutation rowtypesr seen
permutation sorted seen
permutation sortedr seen
permutation log logged
