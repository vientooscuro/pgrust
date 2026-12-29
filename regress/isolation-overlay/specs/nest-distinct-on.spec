# A DISTINCT ON that a nested loop runs again for every outer row. Expected output from PostgreSQL 19.

setup
{
  CREATE TABLE ndo_a(id int, g int, t text); INSERT INTO ndo_a SELECT i, i % 5, 'v' || i FROM generate_series(1, 12) i; ANALYZE ndo_a;
  CREATE TABLE ndo_b(id int, g int, t text); INSERT INTO ndo_b SELECT i, i % 5, 'v' || i FROM generate_series(1, 12) i; ANALYZE ndo_b;
}

teardown
{
  DROP TABLE ndo_a, ndo_b;
}

session s
step left	{ SELECT a.id, l.c1 FROM ndo_a a LEFT JOIN LATERAL (SELECT DISTINCT ON (b.g) b.g c0, b.id c1 FROM ndo_b b WHERE a.g IS DISTINCT FROM b.id ORDER BY b.g, b.id) l ON a.id = l.c1 ORDER BY 1, 2; }
step inner	{ SELECT a.id, l.c0, l.c1 FROM ndo_a a JOIN LATERAL (SELECT DISTINCT ON (b.g) b.g c0, b.id c1 FROM ndo_b b WHERE a.g <> b.id ORDER BY b.g, b.id) l ON true ORDER BY 1, 2, 3; }
step nulls	{ SELECT a.id, l.* FROM ndo_a a JOIN LATERAL (SELECT DISTINCT ON (nullif(b.g, 2)) nullif(b.g, 2) c0, b.id c1, b.t FROM ndo_b b WHERE a.g <> b.id ORDER BY nullif(b.g, 2) NULLS FIRST, b.id) l ON l.c0 IS NULL ORDER BY 1, 2, 3; }
step lim	{ SELECT a.id, l.* FROM ndo_a a JOIN LATERAL (SELECT DISTINCT ON (b.g) b.g c0, b.id c1 FROM ndo_b b WHERE a.g <> b.id ORDER BY b.g, b.id LIMIT 2) l ON true ORDER BY 1, 2, 3; }
step many	{ SELECT count(*), sum(c1), sum(x) FROM ndo_a a JOIN LATERAL (SELECT DISTINCT ON (b.g) b.g c0, b.id c1 FROM ndo_b b WHERE a.g <> b.id ORDER BY b.g, b.id) l ON true, generate_series(1, 3000) x; }
step rows	{ SELECT a.id, l.c1, x FROM ndo_a a JOIN LATERAL (SELECT DISTINCT ON (b.g) b.g c0, b.id c1 FROM ndo_b b WHERE a.g <> b.id ORDER BY b.g, b.id) l ON true, generate_series(1, 2) x WHERE a.id < 4 ORDER BY 1, 2, 3; }
step pulled	{ WITH w AS MATERIALIZED (SELECT a.id, l.c1 FROM ndo_a a LEFT JOIN LATERAL (SELECT DISTINCT ON (b.g) b.g c0, b.id c1 FROM ndo_b b WHERE a.g <> b.id ORDER BY b.g, b.id) l ON true) SELECT count(*) FROM (SELECT * FROM w LIMIT 7) x; }
step apart	{ WITH w AS MATERIALIZED (SELECT a.id, l.c1 FROM ndo_a a LEFT JOIN LATERAL (SELECT DISTINCT ON (b.g) b.g c0, b.id c1 FROM ndo_b b WHERE a.g <> b.id ORDER BY b.g, b.id) l ON true) SELECT x.id, x.c1, y.n FROM w x, LATERAL (SELECT count(*) n FROM w WHERE w.id = x.id AND w.c1 <= x.c1) y WHERE x.id < 5 ORDER BY 1, 2; }
step fetch	{ BEGIN; DECLARE c CURSOR FOR SELECT a.id, l.c1, x FROM ndo_a a, LATERAL (SELECT DISTINCT ON (b.g) b.g c0, b.id c1 FROM ndo_b b WHERE a.g <> b.id ORDER BY b.g, b.id) l, generate_series(1, 2) x; FETCH 3 FROM c; FETCH 4 FROM c; FETCH 6 FROM c; MOVE ALL IN c; COMMIT; }

permutation left inner nulls lim many rows pulled apart fetch
