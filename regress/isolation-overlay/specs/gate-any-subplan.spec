# A one-time WHERE clause with an ANY subquery over a join, a LIMIT subquery, a CTE or a full join.
# Expected output from PostgreSQL 19.

setup
{
  CREATE TABLE gas_a(id int, g int, t text); INSERT INTO gas_a SELECT i, i % 5, 'v' || i FROM generate_series(1, 12) i; ANALYZE gas_a;
  CREATE TABLE gas_b(id int, g int, t text); INSERT INTO gas_b SELECT i, i % 5, 'v' || i FROM generate_series(1, 12) i; ANALYZE gas_b;
}

teardown
{
  DROP TABLE gas_a, gas_b;
}

session s
step join	{ SELECT count(*) FROM gas_a a JOIN gas_b b ON a.id = b.id WHERE 7 <> ANY (SELECT g FROM gas_b); }
step none	{ SELECT count(*) FROM gas_a a JOIN gas_b b ON a.id = b.id WHERE 7 = ANY (SELECT g FROM gas_b); }
step lim	{ SELECT count(*) FROM (SELECT * FROM gas_a ORDER BY t LIMIT 4) a WHERE 7 <> ANY (SELECT g FROM gas_b); }
step cte	{ WITH w AS MATERIALIZED (SELECT * FROM gas_a) SELECT count(*) FROM w WHERE 7 <> ANY (SELECT g FROM gas_b); }
step full	{ SELECT count(*), count(a.id), count(b.id) FROM gas_a a FULL JOIN gas_b b ON a.id = b.id + 3 WHERE 7 <> ALL (SELECT g FROM gas_b); }
step quiet	{ SELECT count(1 / (a.id - a.id)) FROM gas_a a JOIN gas_b b ON a.id = b.id WHERE 7 = ANY (SELECT g FROM gas_b); }
step raise	{ SELECT count(1 / (a.id - a.id)) FROM gas_a a JOIN gas_b b ON a.id = b.id WHERE 7 <> ANY (SELECT g FROM gas_b); }

permutation join none lim cte full quiet raise
