# A function over a correlated subquery in the inner side's index key runs on the nested loop's outer row: its EXECUTE
# privilege is checked as PostgreSQL checks it, in a new program and in one compiled before the privilege was revoked. The
# expected output is what PostgreSQL 19 printed.

setup
{
  CREATE TABLE npe_o(id int); INSERT INTO npe_o SELECT generate_series(1, 3);
  CREATE TABLE npe_i(k int, v int); INSERT INTO npe_i SELECT i % 50, i FROM generate_series(1, 500) i;
  CREATE INDEX ON npe_i(k);
  CREATE TABLE npe_s(id int, v int); INSERT INTO npe_s SELECT i, i * 3 FROM generate_series(1, 9) i;
  ANALYZE npe_o; ANALYZE npe_i; ANALYZE npe_s;
  CREATE FUNCTION npe_f(int) RETURNS int LANGUAGE plpgsql IMMUTABLE AS 'begin return $1 + 1; end';
  CREATE ROLE npe_r; GRANT SELECT ON npe_o, npe_i, npe_s TO npe_r;
}

teardown
{
  DROP TABLE npe_o, npe_i, npe_s; DROP FUNCTION npe_f(int); DROP ROLE npe_r;
}

session s
setup		{ SET enable_hashjoin = off; SET enable_mergejoin = off; SET enable_seqscan = off; SET enable_memoize = off; SET enable_bitmapscan = off; }
step user	{ SET ROLE npe_r; }
step run	{ SELECT o.id, i.v FROM npe_o o JOIN npe_i i ON i.k = npe_f((SELECT max(z.v) FROM npe_s z WHERE z.id = o.id)) ORDER BY 1, 2 LIMIT 3; }
step new	{ SELECT o.id, i.v, 1 FROM npe_o o JOIN npe_i i ON i.k = npe_f((SELECT max(z.v) FROM npe_s z WHERE z.id = o.id)) ORDER BY 1, 2 LIMIT 3; }
step revoke	{ RESET ROLE; REVOKE EXECUTE ON FUNCTION npe_f(int) FROM public; SET ROLE npe_r; }
step reset	{ RESET ROLE; }

permutation user run revoke run new reset
