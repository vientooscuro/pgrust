# What shows the order a writing CTE runs in without reading its table: a row's xmax, a setting one part changes, code in a
# CHECK or a domain, the numbers a CTE took before the main plan raised. PostgreSQL runs a CTE nothing reads after the main
# plan. Answered as PostgreSQL does or refused (0A000). e1: EXPLAIN ANALYZE runs a copy of a plan served only by the
# search's last question (exec last_resort.rs), its nodes counted.
setup
{
  CREATE TABLE oa(id serial PRIMARY KEY, v int); CREATE TABLE ot(id int PRIMARY KEY, v int); INSERT INTO ot VALUES (1, 1), (2, 2); CREATE TABLE oz(x int); INSERT INTO oz VALUES (0);
  CREATE TABLE oc(v int CHECK (set_config('my.v', v::text, false) IS NOT NULL)); CREATE DOMAIN od AS int CHECK (set_config('my.v', value::text, false) IS NOT NULL); CREATE TABLE os(v int); INSERT INTO os VALUES (1), (9);
  CREATE TYPE om AS ENUM ('ok'); CREATE FUNCTION omj(om) RETURNS json LANGUAGE plpgsql AS 'DECLARE n int; BEGIN SELECT count(*) INTO n FROM oa; RETURN to_json(n); END'; CREATE CAST (om AS json) WITH FUNCTION omj(om);
  CREATE TABLE oe(x int); CREATE TABLE of(a int CHECK (a < 5));
}
teardown { DROP TABLE oa, ot, oz, oc, os, oe, of; DROP DOMAIN od; DROP CAST (om AS json); DROP FUNCTION omj(om); DROP TYPE om; }
session s1
setup { SET my.v = '1'; }
step cell { WITH c AS (UPDATE ot SET v = v + 1) SELECT id, xmax <> 0 AS marked FROM ot ORDER BY id; }
step cellread { WITH c AS (UPDATE ot SET v = v + 1 RETURNING id) SELECT ot.id, ot.xmax <> 0 AS marked FROM ot JOIN c USING (id) ORDER BY 1; }
step set { WITH c AS (INSERT INTO os SELECT set_config('my.v', '2', false)::int) SELECT current_setting('my.v'); }
step check { WITH c AS (INSERT INTO oc VALUES (7)) SELECT current_setting('my.v'); }
step domain { WITH c AS (INSERT INTO os SELECT 8::int::od) SELECT current_setting('my.v'); }
step raise { WITH c AS (INSERT INTO oa DEFAULT VALUES) SELECT 1 / x FROM oz; }
step last { SELECT last_value, is_called FROM oa_id_seq; }
step e1 { EXPLAIN (ANALYZE, COSTS off, TIMING off, SUMMARY off, BUFFERS off) WITH m AS (MERGE INTO ot USING os ON ot.id = os.v WHEN MATCHED THEN UPDATE SET v = ot.v + 1 RETURNING ot.id) INSERT INTO os SELECT id FROM m; }
# a domain's CHECK inside an array's input function, an enum's own cast to json, and a CTE whose error an empty join never read
step array { WITH c AS (INSERT INTO os SELECT ((chr(123) || '8' || chr(125))::od[])[1] RETURNING v), d AS (INSERT INTO oz VALUES (1) RETURNING x) SELECT current_setting('my.v') FROM d; }
step json { WITH a AS (INSERT INTO oa(v) VALUES (1) RETURNING id), b AS (INSERT INTO os VALUES (2) RETURNING v) SELECT to_json('ok'::om), v FROM b; }
step unread { WITH w AS (INSERT INTO of SELECT g FROM generate_series(1, 9) g RETURNING a) SELECT * FROM oe JOIN w ON oe.x = w.a; }
permutation cell cellread
permutation array
permutation json
permutation unread
permutation set
permutation check
permutation domain
permutation raise last
permutation e1
