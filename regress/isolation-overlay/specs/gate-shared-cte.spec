# A one-time WHERE clause that is false and reads the CTE its subquery reads: the subquery, which
# would fail, never runs. Expected output from PostgreSQL 19.

setup
{
  CREATE TABLE gsc_a(id int, g int, t text); INSERT INTO gsc_a SELECT i, i % 5, 'v' || i FROM generate_series(1, 12) i; ANALYZE gsc_a;
}

teardown
{
  DROP TABLE gsc_a;
}

session s
step shut	{ WITH w AS MATERIALIZED (SELECT id, 'abd' || id AS t FROM gsc_a) SELECT max(x) FROM (SELECT t::int x FROM w ORDER BY t::int LIMIT 3) z WHERE (SELECT max(id) FROM w) < 0; }
step open	{ WITH w AS MATERIALIZED (SELECT id, 'abd' || id AS t FROM gsc_a) SELECT max(x) FROM (SELECT t::int x FROM w ORDER BY t::int LIMIT 3) z WHERE (SELECT max(id) FROM w) > 0; }
step fine	{ WITH w AS MATERIALIZED (SELECT id, id::text AS t FROM gsc_a) SELECT max(x) FROM (SELECT t::int x FROM w ORDER BY t::int LIMIT 3) z WHERE (SELECT max(id) FROM w) > 0; }

permutation shut open fine
