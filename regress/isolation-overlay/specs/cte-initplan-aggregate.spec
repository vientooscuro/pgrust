# A subquery run per outer row that aggregates a CTE and compares it with another aggregate over the same CTE. Expected output
# from PostgreSQL 19.
setup
{
  CREATE TABLE cia_o (k int); INSERT INTO cia_o SELECT generate_series(1, 6); INSERT INTO cia_o VALUES (NULL);
  CREATE TABLE cia_g (v int, t text); INSERT INTO cia_g SELECT i % 5 + 1, repeat('x', 500) || i FROM generate_series(1, 40) i;
  CREATE SEQUENCE cia_s; ANALYZE cia_o; ANALYZE cia_g;
}
teardown { DROP TABLE cia_o, cia_g; DROP SEQUENCE cia_s; }

session s
step summed { SELECT o.k, (WITH c AS (SELECT v m, t FROM cia_g WHERE v <= o.k) SELECT sum(m) FROM c WHERE m = (SELECT max(m) FROM c)) FROM cia_o o ORDER BY 1; }
step above { SELECT o.k, (WITH c AS (SELECT v m, t FROM cia_g WHERE v >= o.k) SELECT string_agg(m::text, ',' ORDER BY m) FROM c WHERE m > (SELECT avg(m) FROM c)) FROM cia_o o ORDER BY 1; }
step grouped { SELECT o.k, l.* FROM cia_o o LEFT JOIN LATERAL (WITH c AS (SELECT v m, t FROM cia_g WHERE v <= o.k) SELECT m % 2 p, count(*) FROM c WHERE m > (SELECT avg(m) FROM c) GROUP BY 1) l ON true ORDER BY 1, 2; }
step sorted { SELECT o.k, l.* FROM cia_o o LEFT JOIN LATERAL (WITH c AS (SELECT v m, t FROM cia_g WHERE v <= o.k) SELECT m FROM c WHERE m >= (SELECT avg(m) FROM c) ORDER BY m DESC LIMIT 2) l ON true ORDER BY 1, 2; }
step share { SELECT o.k, (WITH c AS (SELECT v m, t FROM cia_g WHERE v <= o.k) SELECT round(max(m) * 1.0 / (SELECT sum(m) FROM c), 4) FROM c) FROM cia_o o ORDER BY 1; }
step two { SELECT o.k, (WITH c AS (SELECT v m, t FROM cia_g WHERE v <= o.k) SELECT sum(m) FROM c WHERE m > (SELECT min(m) FROM c) AND m < (SELECT max(m) FROM c)) FROM cia_o o ORDER BY 1; }
step groupedcte { SELECT o.k, (WITH c AS (SELECT v m, count(*) n FROM cia_g WHERE v >= o.k GROUP BY v) SELECT sum(n) FROM c WHERE n = (SELECT max(n) FROM c)) FROM cia_o o ORDER BY 1; }
step called { SELECT o.k, (WITH c AS MATERIALIZED (SELECT v m, nextval('cia_s') FROM cia_g WHERE v = o.k) SELECT sum(m) FROM c WHERE m = (SELECT max(m) FROM c)) FROM cia_o o ORDER BY 1; }
step calls { SELECT last_value FROM cia_s; }
step updated { BEGIN; UPDATE cia_o o SET k = (WITH c AS (SELECT v m, t FROM cia_g WHERE v <= o.k) SELECT sum(m) FROM c WHERE m > (SELECT avg(m) FROM c)); SELECT * FROM cia_o ORDER BY 1; ROLLBACK; }
step fetched { BEGIN; DECLARE c CURSOR FOR SELECT o.k, (WITH c AS (SELECT v m, t FROM cia_g WHERE v <= o.k) SELECT sum(m) FROM c WHERE m = (SELECT max(m) FROM c)) FROM cia_o o ORDER BY 1; FETCH 1 FROM c; FETCH 2 FROM c; FETCH ALL FROM c; COMMIT; }
step nl { SET enable_hashjoin = off; SET enable_material = off; }
step small { SET work_mem = '64kB'; }

permutation summed above grouped sorted share two groupedcte called calls updated fetched nl summed above grouped sorted share two groupedcte called calls updated fetched small summed above grouped sorted share two groupedcte called calls updated fetched
