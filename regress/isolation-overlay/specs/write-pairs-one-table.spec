# Two writes of one statement into one table, referenced by a CASCADE and a plain foreign key, with a second unique index:
# update-or-insert, an UPDATE beside an INSERT, a DELETE or another UPDATE. Where they cannot meet in a row nor in a key, any
# order leaves the same (lowerv4 write_order.rs `apart`); where two may take one row, the later refuses as it meets it
# (0A000, `WritePlan::alone`); an INSERT beside a DELETE or beside an UPDATE of a key keeps PostgreSQL's order or is refused.
setup
{
  CREATE TABLE po(id int PRIMARY KEY, code text UNIQUE, note text); CREATE TABLE pi(id int PRIMARY KEY, o int REFERENCES po ON DELETE CASCADE); CREATE TABLE pn(o int REFERENCES po);
  INSERT INTO po SELECT g, 'c' || g, 'n' FROM generate_series(1, 9) g; INSERT INTO pi SELECT g, 1 + g % 9 FROM generate_series(1, 9) g; INSERT INTO pn VALUES (3);
  CREATE TABLE pp(id int PRIMARY KEY, v int) PARTITION BY RANGE (id); CREATE TABLE pp1 PARTITION OF pp FOR VALUES FROM (0) TO (5); CREATE TABLE pp2 PARTITION OF pp FOR VALUES FROM (5) TO (30); INSERT INTO pp SELECT g, g FROM generate_series(1, 9) g;
}
teardown { DROP TABLE pi, pn, po, pp; }
session s1
step upsert { WITH u AS (UPDATE po SET note = 'z' WHERE id = 5 RETURNING id) INSERT INTO po SELECT 5, 'x', 'new' WHERE NOT EXISTS (SELECT 1 FROM u); }
step upsertnew { WITH u AS (UPDATE po SET note = 'z' WHERE id = 50 RETURNING id), i AS (INSERT INTO po SELECT 50, 'x', 'new' WHERE NOT EXISTS (SELECT 1 FROM u) RETURNING id) SELECT * FROM u UNION ALL SELECT * FROM i; }
step three { WITH a AS (UPDATE po SET note = 'a' WHERE id = 1 RETURNING id), b AS (DELETE FROM po WHERE id = 2 RETURNING id) SELECT (SELECT id FROM a), (SELECT id FROM b); }
step meet { WITH a AS (UPDATE po SET note = 'a' WHERE id < 5 RETURNING id), b AS (UPDATE po SET note = 'b' WHERE id > 3 RETURNING id) SELECT (SELECT count(*) FROM a), (SELECT count(*) FROM b); }
step meetdel { WITH a AS (UPDATE po SET note = 'a' WHERE id < 8 RETURNING id), b AS (DELETE FROM po WHERE id > 6 RETURNING id) SELECT (SELECT count(*) FROM a), (SELECT count(*) FROM b); }
step meetjoin { WITH a AS (UPDATE po SET note = 'a' WHERE id < 5 RETURNING id), b AS (UPDATE po SET note = 'b' WHERE id > 3 RETURNING id) SELECT a.id, b.id FROM a, b ORDER BY 1, 2 LIMIT 1; }
step apartjoin { WITH a AS (UPDATE po SET note = 'a' WHERE id < 5 RETURNING id), b AS (UPDATE po SET note = 'b' WHERE id > 7 RETURNING id) SELECT a.id, b.id FROM a, b ORDER BY 1, 2 LIMIT 1; }
step delmeetjoin { WITH a AS (UPDATE po SET note = 'a' WHERE id < 8 RETURNING id), b AS (DELETE FROM po WHERE id > 6 RETURNING id) SELECT a.id, b.id FROM a, b ORDER BY 1, 2 LIMIT 1; }
step nothing { WITH a AS (UPDATE po SET note = 'a' WHERE id = 5 RETURNING id), b AS (INSERT INTO po VALUES (5, 'x', 'i'), (50, 'y', 'i') ON CONFLICT DO NOTHING RETURNING id) SELECT a.id, b.id AS b FROM a, b; }
step key { WITH a AS (UPDATE po SET code = 'c99' WHERE id = 6 RETURNING id), b AS (INSERT INTO po VALUES (70, 'c6', 'i') RETURNING id) SELECT (SELECT id FROM a), (SELECT id FROM b); }
step insdel { WITH a AS (INSERT INTO po VALUES (7, 'c70', 'i') RETURNING id), b AS (DELETE FROM po WHERE id = 7 RETURNING id) SELECT (SELECT id FROM a), (SELECT id FROM b); }
step dels { WITH a AS (DELETE FROM po WHERE id = 3 RETURNING id), b AS (DELETE FROM po WHERE id = 4 RETURNING id) SELECT (SELECT id FROM a), (SELECT id FROM b); }
step leaves { WITH a AS (INSERT INTO pn VALUES (1)) UPDATE pp SET v = 0 WHERE id > 3; }
step moved { WITH a AS (INSERT INTO pn VALUES (1)) UPDATE pp SET id = id + 10 WHERE id BETWEEN 3 AND 7; }
step leafpair { WITH a AS (UPDATE pp SET v = 1 WHERE id < 7 RETURNING id), b AS (INSERT INTO pp VALUES (20, 20), (0, 0) RETURNING id) SELECT (SELECT count(*) FROM a), (SELECT count(*) FROM b); }
step prows { SELECT tableoid::regclass AS t, * FROM pp ORDER BY id; }
step rows { SELECT * FROM po ORDER BY id; SELECT * FROM pi ORDER BY id; }
permutation upsert upsertnew rows
permutation three rows
permutation meet rows
permutation meetdel rows
permutation meetjoin rows
permutation apartjoin rows
permutation delmeetjoin rows
permutation nothing rows
permutation key rows
permutation insdel rows
permutation dels rows
permutation leaves prows
permutation moved prows
permutation leafpair prows
