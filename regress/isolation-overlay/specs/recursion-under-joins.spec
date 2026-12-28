# A recursive union on either side of a hash join below another join: a build over it waits for the row PostgreSQL builds
# at, a RIGHT or FULL join above it hands its rows on as they come, and a union that never ends is not run where
# PostgreSQL's empty join input skips it (the steps `endless_`). A recursion with a depth limit may run under another plan
# of its statement (the steps `bounded`). The expected output is what PostgreSQL 19 printed.

setup
{
  CREATE TABLE ruj_a(id int, g int); INSERT INTO ruj_a SELECT i, i % 5 FROM generate_series(1, 12) i;
  CREATE TABLE ruj_b(id int, a int, y int); INSERT INTO ruj_b SELECT i, i / 3, nullif(i % 7, 4) FROM generate_series(2, 30) i;
  CREATE TABLE ruj_c(z int); INSERT INTO ruj_c SELECT i % 4 FROM generate_series(1, 20) i;
  CREATE TABLE ruj_e(id int);
  ANALYZE ruj_a; ANALYZE ruj_b; ANALYZE ruj_c; ANALYZE ruj_e;
}

teardown
{
  DROP TABLE ruj_a, ruj_b, ruj_c, ruj_e;
}

session s
step hash	{ SET enable_mergejoin = off; SET enable_nestloop = off; }
step leftleft	{ WITH RECURSIVE r(id, l) AS (SELECT 1, 0 UNION ALL SELECT b.id, l + 1 FROM r JOIN ruj_b b ON b.a = r.id) SELECT o.id, s.id, x.m FROM ruj_a o LEFT JOIN ruj_b s ON s.a = o.id AND s.y > 4 LEFT JOIN (SELECT id, min(l) m FROM r GROUP BY id) x ON x.id = o.id ORDER BY 1, 2; }
step semi	{ WITH RECURSIVE r(id, l) AS (SELECT 1, 0 UNION ALL SELECT b.id, l + 1 FROM r JOIN ruj_b b ON b.a = r.id) SELECT o.id, x.m FROM ruj_a o LEFT JOIN (SELECT id, min(l) m FROM r GROUP BY id) x ON x.id = o.id WHERE EXISTS (SELECT 1 FROM ruj_b e WHERE e.a = o.id AND e.y > 2) ORDER BY 1; }
step in_agg	{ WITH RECURSIVE r(id, l) AS (SELECT 1, 0 UNION ALL SELECT b.id, l + 1 FROM r JOIN ruj_b b ON b.a = r.id) SELECT o.id, x.m FROM ruj_a o LEFT JOIN (SELECT id, min(l) m FROM r GROUP BY id) x ON x.id = o.id WHERE o.g IN (SELECT z FROM ruj_c) ORDER BY 1; }
step in_rows	{ WITH RECURSIVE r(id, l) AS (SELECT 1, 0 UNION ALL SELECT b.id, l + 1 FROM r JOIN ruj_b b ON b.a = r.id) SELECT o.id, x.l FROM ruj_a o LEFT JOIN r x ON x.id = o.id WHERE o.g IN (SELECT z FROM ruj_c) ORDER BY 1; }
step full	{ WITH RECURSIVE r(id, l) AS (SELECT 1, 0 UNION ALL SELECT b.id, l + 1 FROM r JOIN ruj_b b ON b.a = r.id) SELECT o.id, x.id, x.m FROM ruj_a o FULL JOIN (SELECT id, min(l) m FROM r GROUP BY id) x ON x.id = o.id ORDER BY 1, 2; }
step full_anti	{ WITH RECURSIVE r(id, l) AS (SELECT 1, 0 UNION ALL SELECT b.id, l + 1 FROM r JOIN ruj_b b ON b.a = r.id) SELECT o.id, x.l FROM ruj_a o FULL JOIN r x ON x.id = o.id WHERE NOT EXISTS (SELECT 1 FROM ruj_c c WHERE c.z = o.id) ORDER BY 1, 2; }
step late_wait	{ WITH RECURSIVE r(id, l) AS (SELECT 1, 0 WHERE false UNION ALL SELECT b.id, l + 1 FROM r JOIN ruj_b b ON b.a = r.id) SELECT count(*), count(x.id) FROM ruj_a o LEFT JOIN (SELECT id, l FROM r ORDER BY l, id LIMIT 5) x ON x.id = o.id WHERE EXISTS (SELECT 1 FROM ruj_b e WHERE e.a = o.id AND e.y > 2); }
step endless_outer	{ WITH RECURSIVE r(id, l) AS (SELECT 1, 0 UNION ALL SELECT id, l FROM r) SELECT o.id, x.m FROM ruj_e o LEFT JOIN ruj_b s ON s.a = o.id LEFT JOIN (SELECT id, min(l) m FROM r GROUP BY id) x ON x.id = o.id; }
step endless_in	{ WITH RECURSIVE r(id, l) AS (SELECT 1, 0 UNION ALL SELECT id, l FROM r) SELECT o.id, x.l FROM ruj_a o LEFT JOIN r x ON x.id = o.id WHERE o.g IN (SELECT id FROM ruj_e); }
step merge	{ RESET enable_mergejoin; SET enable_hashjoin = off; }
step bounded	{ WITH RECURSIVE r(id, l) AS (SELECT 1, 0 UNION ALL SELECT b.id, l + 1 FROM r JOIN ruj_b b ON b.a = r.id WHERE l < 4) SELECT o.id, x.id AS xid, x.m FROM ruj_a o FULL JOIN (SELECT id, min(l) m FROM r GROUP BY id) x ON x.id = o.id WHERE EXISTS (SELECT 1 FROM ruj_b e WHERE e.a = o.id AND e.y > 2) ORDER BY 1, 2; }
step nohash	{ SET enable_hashagg = off; }
step bounded_sorted	{ WITH RECURSIVE r(id, l) AS (SELECT 1, 0 UNION ALL SELECT b.id, l + 1 FROM r JOIN ruj_b b ON b.a = r.id WHERE l < 4) SELECT o.id, x.id AS xid, x.m FROM ruj_a o FULL JOIN (SELECT id, min(l) m FROM r GROUP BY id) x ON x.id = o.id WHERE EXISTS (SELECT 1 FROM ruj_b e WHERE e.a = o.id AND e.y > 2) ORDER BY 1, 2; }

permutation hash leftleft semi in_agg in_rows full full_anti late_wait endless_outer endless_in merge bounded nohash bounded_sorted
