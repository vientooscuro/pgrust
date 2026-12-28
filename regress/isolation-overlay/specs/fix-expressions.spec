# Values and errors of expressions and utility statements: SQL/JSON errors by row, to_char and right() at the ends of int4, word
# lengths of text search, names of a SQL body's parameters, deparsed SQL, primary keys over columns the command replaces, a
# hash partition of a modulus near 2^31, and an aggregate's second sort key on its one input.

setup
{
 CREATE DOMAIN dnn AS int CHECK (VALUE IS NOT NULL); CREATE DOMAIN d10 AS int CHECK (1 / coalesce(VALUE, 0) = 0); CREATE TABLE tgt (id int, set text); CREATE DOMAIN dpos AS int CHECK (VALUE > 0);
 CREATE TABLE one (x int); INSERT INTO one VALUES (1);
}

teardown
{
 DROP TABLE tgt, one; DROP DOMAIN dnn, d10, dpos;
}

session s1
step to_char	{ SELECT to_char(3, '9V99999999'); SELECT to_char(3, '9V999999999'); SELECT to_char(2147483647, '9V9'); }
step right	{ SELECT left('ahoj', -2147483648) l, right('ahoj', -2147483648) r, right('жук', -2147483648) r2; }
step json_null	{ SELECT jv IS NULL AS n, json_value(jv, '$' RETURNING int DEFAULT 1 ON EMPTY DEFAULT 1 ON ERROR) v FROM (VALUES ('"x"'::jsonb), (NULL), ('"y"')) t(jv); }
step json_default	{ SELECT json_value('"a"', '$' RETURNING int DEFAULT (('a' || (random() * 0)::int)::int + 0) ON ERROR); }
step json_domain	{ SELECT json_value(jsonb '"x"', '$' RETURNING d10 DEFAULT 11 ON ERROR); }
step json_nested	{ SELECT json_value(jsonb_build_object(), '$.a' RETURNING dpos DEFAULT to_char(now(), '"x"')::int ON EMPTY) FROM one; }
step json_operand	{ SELECT json_value(jsonb_build_object(), '$.a' RETURNING int DEFAULT to_char(now(), '"a"')::int + 1 ON EMPTY) FROM one; }
step json_later	{ SELECT json_value(jsonb_build_object(), '$.a' RETURNING int DEFAULT to_char(now(), '"a"')::int + 1 / (random() * 0)::int ON EMPTY) FROM one; }
step json_passing	{ SELECT json_value(jsonb 'null', '$c' PASSING 'abc'::name AS c) a, json_query(jsonb 'null', '$c' PASSING 'ab'::char(3) AS c) b; }
step json_table	{ SELECT * FROM json_table(jsonb_build_object('k', ROW(1, 2) < ROW(3, 4)), '$' COLUMNS (a bool PATH '$.k')); SELECT * FROM json_table(jsonb 'null', '$' PASSING 'a' < 'b' COLLATE "C" AS x COLUMNS (a bool PATH '$x')); }
step json_mutable	{ CREATE INDEX tgt_j ON tgt ((json_value(set::jsonb, NULL::jsonpath PASSING now() AS x))); }
step words	{ SELECT length(to_tsvector('simple', repeat('a', 2047))) a, length(repeat('a', 2047)::tsvector) b, length(array_to_tsvector(ARRAY[repeat('a', 2047)])) c; }
step sort_keys	{ SELECT array_agg(r ORDER BY r USING <, r USING *<) FROM (VALUES (row(-0.0::float8)), (row(0.0::float8))) v(r); SELECT array_agg(DISTINCT r ORDER BY r USING <, r USING *<) FROM (VALUES (row(-0.0::float8)), (row(0.0::float8))) v(r), generate_series(1, 2) i; }
step body	{ CREATE FUNCTION fo(OUT o1 int, i1 int, OUT o2 text, i2 text) LANGUAGE sql BEGIN ATOMIC SELECT i1 + 1, i2 || 'x'; END; SELECT * FROM fo(3, 'q'); CREATE FUNCTION fp(OUT o1 int, int) LANGUAGE sql BEGIN ATOMIC SELECT $1 + 1; END; SELECT pg_get_functiondef('fp'::regproc); DROP FUNCTION fo, fp; }
step deparse	{ CREATE VIEW dv AS SELECT ((x > 0 OR y > 0) IN (SELECT false)) AS a, ((x < y) <> ALL (SELECT false)) AS b FROM (VALUES (1, 2)) v(x, y); SELECT pg_get_viewdef('dv', true); DROP VIEW dv; CREATE FUNCTION fu() RETURNS void LANGUAGE sql BEGIN ATOMIC UPDATE tgt AS set SET id = set.id + 1; END; SELECT pg_get_function_sqlbody('fu'::regproc); DROP FUNCTION fu; }
step key	{ CREATE TABLE ak (id int NOT NULL); ALTER TABLE ak DROP COLUMN id, ADD COLUMN id int, ADD PRIMARY KEY (id); DROP TABLE ak; CREATE TABLE ak (id int NOT NULL); ALTER TABLE ak ALTER COLUMN id DROP NOT NULL, ADD PRIMARY KEY (id); SELECT attnotnull FROM pg_attribute WHERE attrelid = 'ak'::regclass AND attname = 'id'; DROP TABLE ak; }
step identity	{ CREATE TABLE ri (id int); INSERT INTO ri VALUES (NULL); ALTER TABLE ri ADD CONSTRAINT ri_nn NOT NULL id NOT VALID; CREATE UNIQUE INDEX ri_i ON ri (id); ALTER TABLE ri REPLICA IDENTITY USING INDEX ri_i; }
step hash	{ CREATE TABLE hp (a int) PARTITION BY HASH (a); CREATE TABLE hp1 PARTITION OF hp FOR VALUES WITH (modulus 3, remainder 1); }
step hash_wide	{ CREATE TABLE hp2 PARTITION OF hp FOR VALUES WITH (modulus 2147483646, remainder 2); }
step clean	{ DROP TABLE IF EXISTS ri, hp; }
step phase	{ SELECT pg_indexam_progress_phasename(403, 4294967297) IS NULL AS n; }

permutation to_char right json_null json_default json_domain json_nested json_operand json_later json_passing json_table json_mutable words sort_keys body deparse key identity hash hash_wide clean phase
