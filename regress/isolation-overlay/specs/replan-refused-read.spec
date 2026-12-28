# A read whose first plan has no program runs under another one on every road: a simple Query, a prepared statement (custom
# and generic), a PL/pgSQL and a SQL function, a cursor, CREATE TABLE AS, a materialized view, COPY and INSERT ... SELECT.
# The expected output is what PostgreSQL 19 printed.

setup
{
  CREATE TABLE rr_o(k int); INSERT INTO rr_o SELECT g % 7 FROM generate_series(1, 40) g;
  CREATE TABLE rr_c(id int, parent int, dim int); INSERT INTO rr_c SELECT g, g % 9, g % 5 FROM generate_series(1, 60) g;
  CREATE INDEX ON rr_c(parent);
  CREATE TABLE rr_d(dim int, w numeric); INSERT INTO rr_d SELECT g, g * 1.5 FROM generate_series(0, 3) g;
  ANALYZE rr_o; ANALYZE rr_c; ANALYZE rr_d;
  CREATE VIEW rr_v AS SELECT o.k, c.id, c.w FROM rr_o o LEFT JOIN LATERAL (SELECT x.id, d.w FROM rr_c x LEFT JOIN rr_d d ON d.dim = x.dim WHERE x.parent = o.k OFFSET 0) c ON true;
  CREATE FUNCTION rr_sql(int) RETURNS SETOF numeric LANGUAGE sql STABLE AS 'SELECT sum(w) FROM rr_v WHERE k >= $1';
  CREATE FUNCTION rr_pl(n int) RETURNS text LANGUAGE plpgsql AS $$
  DECLARE t int; s numeric; r record; j bigint := 0;
  BEGIN
    SELECT count(*), sum(w) INTO t, s FROM rr_v WHERE k >= n;
    FOR r IN SELECT id FROM rr_v WHERE k >= n LOOP j := j + coalesce(r.id, 0); END LOOP;
    RETURN t || ' ' || s || ' ' || j;
  END $$;
}

teardown
{
  DROP FUNCTION rr_pl(int), rr_sql(int);
  DROP VIEW rr_v;
  DROP TABLE rr_o, rr_c, rr_d;
}

session s
setup		{ SET enable_hashjoin = off; SET enable_mergejoin = off; }
step q		{ SELECT count(*), sum(id), sum(w) FROM rr_v; }
step ord	{ SELECT * FROM rr_v ORDER BY k, id, w LIMIT 4; }
step dist	{ SELECT DISTINCT k, w FROM rr_v WHERE w > 2 ORDER BY k, w LIMIT 5; }
step win	{ SELECT k, id, n FROM (SELECT k, id, row_number() OVER (PARTITION BY k ORDER BY id) AS n FROM rr_v) x WHERE n = 2 ORDER BY k; }
step prep	{ PREPARE rr_p(int) AS SELECT count(*), sum(w) FROM rr_v WHERE k >= $1; }
step ex		{ EXECUTE rr_p(2); }
step gen	{ SET plan_cache_mode = force_generic_plan; }
step ex2	{ EXECUTE rr_p(3); }
step sql	{ SELECT * FROM rr_sql(1); }
step pl		{ SELECT rr_pl(1); }
step cur	{ BEGIN; DECLARE rr_cur CURSOR FOR SELECT k, id, w FROM rr_v ORDER BY k, id, w; }
step f3		{ FETCH 3 FROM rr_cur; }
step end	{ COMMIT; }
step ctas	{ CREATE TEMP TABLE rr_t AS SELECT * FROM rr_v; SELECT count(*), sum(id), sum(w) FROM rr_t; }
step ins	{ CREATE TEMP TABLE rr_i (LIKE rr_v); INSERT INTO rr_i SELECT * FROM rr_v; SELECT count(*), sum(w) FROM rr_i; }
step mv		{ CREATE MATERIALIZED VIEW rr_m AS SELECT * FROM rr_v; REFRESH MATERIALIZED VIEW rr_m; SELECT count(*), sum(id) FROM rr_m; DROP MATERIALIZED VIEW rr_m; }
step bad	{ SELECT k, 1 / (id - 60) FROM rr_v WHERE id = 60; }
step agg	{ CREATE TEMP TABLE rr_a AS SELECT o.k, d.a FROM rr_o o LEFT JOIN (SELECT parent, array_agg(id ORDER BY id) AS a FROM rr_c GROUP BY parent) d ON d.parent = o.k; SELECT DISTINCT k, a FROM rr_a ORDER BY k LIMIT 3; }

permutation q ord dist win
permutation prep ex ex gen ex2 ex2 sql pl
permutation cur f3 f3 end q
permutation ctas ins mv
permutation bad q agg
