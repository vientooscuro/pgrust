# A WITH query's sort fails while a hash join's build reads the query's first row: the build's reader raises the error, or no row
# reaches the join and nothing raises (win). The constant column makes the build pull the query. Expected output from PostgreSQL 19.

setup
{
  CREATE TABLE prs_a(id int, g int, t text); INSERT INTO prs_a SELECT i, i % 5, CASE WHEN i = 30 THEN 'x' ELSE i::text END FROM generate_series(1, 40) i;
  CREATE TABLE prs_b(id int, g int, n int); INSERT INTO prs_b SELECT i, i % 7, i % 3 FROM generate_series(1, 60) i; ANALYZE prs_a, prs_b;
}

teardown
{
  DROP TABLE prs_a, prs_b;
}

session s
setup		{ SET enable_nestloop = off; SET enable_mergejoin = off; }
step fails	{ WITH w AS MATERIALIZED (SELECT id v, 1 c FROM prs_a WHERE t::int > 0 ORDER BY id) SELECT count(*) FROM prs_b b JOIN w ON b.g = w.c; }
step norow	{ WITH w AS MATERIALIZED (SELECT id v, 1 c FROM prs_a WHERE t::int > 0 ORDER BY id) SELECT count(*) FROM (SELECT * FROM prs_b WHERE id > 999) b JOIN w ON b.g = w.c; }
step leftj	{ WITH w AS MATERIALIZED (SELECT id v, 1 c FROM prs_a WHERE t::int > 0 ORDER BY id) SELECT b.id, w.v FROM prs_b b LEFT JOIN w ON b.g = w.v; }
step win	{ WITH w AS MATERIALIZED (SELECT sum(g) OVER (PARTITION BY t::int) s, id FROM prs_a) SELECT DISTINCT ON (b.n) x.c FROM (SELECT 'z' c, id FROM w ORDER BY s LIMIT 9) x RIGHT JOIN prs_b b ON x.id = b.id WHERE b.g = 9; }
step winrow	{ WITH w AS MATERIALIZED (SELECT sum(g) OVER (PARTITION BY t::int) s, id FROM prs_a) SELECT DISTINCT ON (b.n) x.c FROM (SELECT 'z' c, id FROM w ORDER BY s LIMIT 9) x RIGHT JOIN prs_b b ON x.id = b.id; }
step fine	{ WITH w AS MATERIALIZED (SELECT id v, 1 c FROM prs_a WHERE id < 30 AND t::int > 0 ORDER BY id) SELECT count(*), sum(w.v) FROM prs_b b JOIN w ON b.g = w.c; }

permutation fails norow leftj win winrow fine
