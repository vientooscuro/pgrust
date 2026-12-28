# A left join over a right join that hands on its unmatched rows after its probe: both parts read the left join's hash
# table, so it is built before the first of them. The expected output is what PostgreSQL 19 printed.

setup
{
  CREATE TABLE lbd_t(id int, g int); INSERT INTO lbd_t SELECT i, i % 7 FROM generate_series(1, 45) i;
  CREATE TABLE lbd_u(id int, g int); INSERT INTO lbd_u SELECT i, i % 9 + 1 FROM generate_series(1, 240) i;
  ANALYZE lbd_t; ANALYZE lbd_u;
}

teardown
{
  DROP TABLE lbd_t, lbd_u;
}

session s
step lim	{ WITH r AS MATERIALIZED (SELECT id i, id l FROM lbd_t WHERE id < 31 LIMIT 30) SELECT count(*), count(c.l) FROM (SELECT b.i, a.id FROM r b LEFT JOIN lbd_u a ON b.i = a.g OFFSET 0) b LEFT JOIN r c ON b.i = c.i; }
step raise	{ WITH r AS MATERIALIZED (SELECT id i, 1 / id l FROM lbd_t WHERE id < 31) SELECT count(*), count(c.l), sum(c.i) FROM (SELECT b.i, a.id FROM r b LEFT JOIN lbd_u a ON b.i = a.g OFFSET 0) b LEFT JOIN r c ON b.i = c.i; }
step rec	{ WITH RECURSIVE r(i, l) AS (SELECT 1, 0 UNION ALL SELECT i + 1, 0 FROM r WHERE i < 30) SELECT count(*), count(c.l) FROM r b LEFT JOIN lbd_u a ON b.i = a.g LEFT JOIN r c ON b.i = c.i AND a.id IS NOT NULL; }
step grp	{ WITH r AS MATERIALIZED (SELECT id i, 1 / id l FROM lbd_t WHERE id < 31) SELECT b.i, count(*), count(c.l) FROM (SELECT b.i, a.id FROM r b LEFT JOIN lbd_u a ON b.i = a.g OFFSET 0) b LEFT JOIN r c ON b.i = c.i GROUP BY 1 HAVING b.i % 5 = 0 ORDER BY 1; }

permutation lim raise rec grp
