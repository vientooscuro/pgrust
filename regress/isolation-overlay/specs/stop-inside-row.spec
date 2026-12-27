# A call that stops inside a row (a function's loop over a query, a full batch, an inner built at the first outer row) goes on with that
# row: a LIMIT or DISTINCT ON over a join counts it once, when the joins after it are through with it. And a group whose key
# is computed from a column a window's input passes up beside it stays one group, as does one whose
# column the planner dropped as equal to a key or a constant, or whose window computes such an expression or groups under another collation or type, and a RIGHT join that spills hands its
# rows on to two more joins.
setup
{
  CREATE TABLE sir_c (id int, name text);
  CREATE TABLE sir_r (cid int, rid int PRIMARY KEY);
  CREATE TABLE sir_s (rid int, tag text);
  CREATE TABLE sir_v (cid int, n int);
  INSERT INTO sir_c SELECT i, 'c' || i FROM generate_series(1, 6) i;
  INSERT INTO sir_r SELECT i, 1000 * i + r FROM generate_series(1, 6) i, generate_series(1, 200) r;
  INSERT INTO sir_s SELECT rid, 't' FROM sir_r;
  INSERT INTO sir_v SELECT i, 1 + k % 5 FROM generate_series(1, 6) i, generate_series(1, 50 * i) k;
  CREATE UNIQUE INDEX sir_ri ON sir_r (cid, rid);
  CREATE COLLATION sir_ci (provider = icu, locale = 'und-u-ks-level2', deterministic = false);
  CREATE TABLE sir_h (id int);
  CREATE TABLE sir_l (hid int, v int);
  CREATE TABLE sir_n (id int PRIMARY KEY, a numeric, b numeric, t text, w text, r int, v varchar);
  INSERT INTO sir_n SELECT i, i % 4 + 0.5, i % 5 + 0.5, 't' || i, (ARRAY['A', 'a', 'B', 'b', 'a'])[1 + i % 5], 4 - i % 4, repeat('v', 1 + i % 4 / 2) || repeat(' ', i % 3) FROM generate_series(1, 20) i;
  INSERT INTO sir_h VALUES (1), (2);
  INSERT INTO sir_l VALUES (1, 1), (1, 3), (1, 2), (2, 5), (2, 7), (2, NULL);
  CREATE TABLE sir_a AS SELECT i id, i % 5000 g, i % 100 a, i % 40 b FROM generate_series(1, 20000) i;
  CREATE TABLE sir_p AS SELECT i id, (i % 1000)::numeric(20,10) / 7 cost FROM generate_series(1, 60000) i WHERE i % 3 > 0;
  CREATE TABLE sir_x AS SELECT i id, i % 40 b FROM generate_series(0, 99) i;
  CREATE TABLE sir_y AS SELECT i id, 'b' || i t FROM generate_series(0, 39) i;
  -- the rows of query q by its first column, read a few at a time as a cursor's are
  CREATE FUNCTION sir_rows(q text) RETURNS TABLE (id int, n bigint, lo int, hi int) LANGUAGE plpgsql AS $$
  DECLARE r record; c bigint[] := array_fill(0, ARRAY[6]); a int[] := array_fill(NULL::int, ARRAY[6]); z int[] := a;
  BEGIN
    FOR r IN EXECUTE q LOOP
      c[r.id] := c[r.id] + 1; a[r.id] := least(a[r.id], r.rid); z[r.id] := greatest(z[r.id], r.rid);
    END LOOP;
    FOR i IN 1..6 LOOP id := i; n := c[i]; lo := a[i]; hi := z[i]; RETURN NEXT; END LOOP;
  END $$;
}
setup { ANALYZE sir_c, sir_r, sir_s, sir_v, sir_h, sir_n, sir_l, sir_a, sir_p, sir_x, sir_y; }

teardown { DROP TABLE sir_c, sir_r, sir_s, sir_v, sir_h, sir_n, sir_l, sir_a, sir_p, sir_x, sir_y; DROP FUNCTION sir_rows; DROP COLLATION sir_ci; }

session s1
setup { SET enable_mergejoin = off; SET enable_hashjoin = off; SET enable_material = off; SET enable_memoize = off; SET max_parallel_workers_per_gather = 0; }
step wait { SELECT c.id, c.name, l.rid, a.n FROM sir_c c LEFT JOIN LATERAL (SELECT r.rid FROM sir_r r JOIN sir_s s ON s.rid = r.rid WHERE r.cid = c.id AND s.tag = 't' ORDER BY r.rid DESC LIMIT 1) l ON true LEFT JOIN (SELECT cid, sum(n * 1) n FROM sir_v GROUP BY 1) a ON a.cid = c.id ORDER BY 1; }
step waitin { SELECT count(*), sum(l.rid), sum(a.n) FROM sir_c c JOIN LATERAL (SELECT r.rid FROM sir_r r JOIN sir_s s ON s.rid = r.rid WHERE r.cid = c.id ORDER BY r.rid LIMIT 1) l ON true LEFT JOIN (SELECT cid, sum(n * 1) n FROM sir_v GROUP BY 1) a ON a.cid = c.id; }
step lim { SELECT * FROM sir_rows('SELECT c.id, l.rid FROM sir_c c LEFT JOIN LATERAL (SELECT r.rid FROM sir_r r JOIN sir_s s ON s.rid = r.rid WHERE r.cid = c.id ORDER BY r.rid LIMIT 1) l ON true LEFT JOIN sir_r x ON x.rid <> c.id'); }
step liminner { SELECT * FROM sir_rows('SELECT c.id, l.rid FROM sir_c c JOIN LATERAL (SELECT r.rid FROM sir_r r JOIN sir_s s ON s.rid = r.rid WHERE r.cid = c.id ORDER BY r.rid LIMIT 1) l ON true JOIN sir_r x ON x.rid <> c.id'); }
step diston { SELECT * FROM sir_rows('SELECT l.cid AS id, l.rid FROM (SELECT DISTINCT ON (r.cid) r.cid, r.rid FROM sir_r r JOIN sir_s s ON s.rid = r.rid ORDER BY r.cid, r.rid) l LEFT JOIN sir_r x ON x.rid <> l.cid'); }
step toplim { SELECT * FROM sir_rows('SELECT l.rid / 1000 AS id, l.rid FROM (SELECT r.rid FROM sir_r r JOIN sir_s s ON s.rid = r.rid ORDER BY r.rid LIMIT 3) l LEFT JOIN sir_r x ON x.rid <> 7'); }
step stream { SET enable_hashagg = off; SET enable_sort = off; SET enable_seqscan = off; SET enable_bitmapscan = off; SELECT * FROM sir_rows('SELECT g.cid AS id, g.n AS rid FROM (SELECT r.cid, max(s.tag || r.cid) m, count(*)::int n FROM sir_r r JOIN sir_s s ON s.rid = r.rid GROUP BY r.cid HAVING max(s.tag || r.cid) > '''' LIMIT 4) g LEFT JOIN sir_r x ON x.rid <> 7'); }

session s2
setup { SET enable_hashagg = off; SET max_parallel_workers_per_gather = 0; }
step grp { SELECT h.id, l.v % 2 AS k, max(l.v % 2) OVER () AS m FROM sir_h h JOIN sir_l l ON l.hid = h.id GROUP BY 1, 2 ORDER BY 1, 2; }
step grpone { SELECT l.v % 2 AS k, max(l.v % 2) OVER () AS m FROM sir_l l GROUP BY 1 ORDER BY 1; }
step grpcnt { SELECT h.id, l.v % 2 AS k, count(*), max(l.v % 2) OVER (PARTITION BY h.id) AS m FROM sir_h h JOIN sir_l l ON l.hid = h.id GROUP BY 1, 2 ORDER BY 1, 2; }
step grpwin { SELECT h.id, l.v % 2 AS k, sum(l.v % 2 + h.id) OVER (ORDER BY h.id, l.v % 2) AS m FROM sir_h h JOIN sir_l l ON l.hid = h.id GROUP BY h.id, l.v % 2 ORDER BY 1, 2; }
step grpsame { SELECT y.b, x.a, x.a + 1 AS k, count(*), max(x.a) OVER (ORDER BY y.b) AS m FROM sir_n x JOIN sir_n y ON x.a = y.b GROUP BY y.b, x.a, x.a + 1 ORDER BY 1; }
step grpconst { SELECT x.a, x.a + 1 AS k, string_agg(x.t, ',' ORDER BY x.t) FROM sir_n x WHERE x.a = 1.5 GROUP BY x.a, x.a + 1; }
step grppk { SELECT x.id, x.id % 2 AS k, x.a, x.a + 1 AS k2, string_agg(x.t, ',' ORDER BY x.t) FROM sir_n x GROUP BY x.id, x.id % 2, x.a + 1 ORDER BY 1 LIMIT 3; }
step grpfix { SELECT x.id % 2 AS k, max(lower(x.w)) OVER () AS m, count(*) FROM sir_n x WHERE lower(x.w) = 'a' GROUP BY lower(x.w), x.id % 2 ORDER BY 1; }
step grpfix2 { SELECT length(x.w) AS k, max(lower(x.w)) OVER () AS m, lower(x.w) AS l FROM sir_n x WHERE lower(x.w) = 'a' GROUP BY lower(x.w), length(x.w); }
step grpsum { SELECT x.id % 2 AS k, max(x.id % 4 + x.r) OVER (ORDER BY x.id % 2) AS m, count(*) FROM sir_n x WHERE x.id % 4 + x.r = 4 GROUP BY x.id % 4 + x.r, x.id % 2 ORDER BY 1; }
step grphaving { SELECT x.id % 2 AS k, max(x.id % 2) OVER () AS m FROM sir_n x WHERE lower(x.w) = 'a' GROUP BY lower(x.w), x.id % 2 HAVING count(*) > length(lower(x.w)) ORDER BY 1; }
step grpequal { SELECT lower(y.w) AS l, count(*), dense_rank() OVER (ORDER BY lower(x.w)) AS r FROM sir_n x JOIN sir_n y ON lower(x.w) = lower(y.w) GROUP BY lower(x.w), lower(y.w) ORDER BY 1; }
step grpsets { SELECT x.id % 3 AS k, x.id % 2 AS j, count(*), max(x.id % 3) OVER () AS m FROM sir_n x GROUP BY ROLLUP (x.id % 3, x.id % 2) ORDER BY 1, 2; }
step grpcoll { SELECT lower(x.w COLLATE sir_ci) AS l, x.id % 2 AS k, count(*) FROM sir_n x WHERE x.w COLLATE sir_ci = 'a' GROUP BY x.w COLLATE sir_ci, x.id % 2 ORDER BY 2; }
step grpcollwin { SELECT x.id % 2 AS k, count(*), max(lower(x.w COLLATE sir_ci)) OVER () AS m FROM sir_n x WHERE x.w COLLATE sir_ci = 'a' GROUP BY x.w COLLATE sir_ci, x.id % 2 ORDER BY 1; }
step grpbpchar { SELECT x.v::bpchar || '|' AS v, x.id % 2 AS k, count(*) FROM sir_n x WHERE x.v::bpchar = 'v' GROUP BY x.v::bpchar, x.id % 2 ORDER BY 2; }
step grphash { SET enable_hashagg = on; SET enable_sort = off; }
step grpmerge { SET enable_hashjoin = off; SET enable_nestloop = off; }

session s3
setup { SET enable_nestloop = off; SET enable_mergejoin = off; SET work_mem = '64kB'; SET hash_mem_multiplier = 1; SET max_parallel_workers_per_gather = 0; }
step spill { SELECT count(*), sum(p.cost), sum(x.b), max(y.t) FROM sir_a r LEFT JOIN sir_p p ON p.id = r.id JOIN sir_x x ON x.id = r.a JOIN sir_y y ON y.id = r.b; }

permutation wait waitin
permutation lim liminner diston toplim stream
permutation grp grpone grpcnt grpwin grpsame grpconst grppk grpfix grpfix2 grpsum grphaving grpequal grpsets grpcoll grpcollwin grpbpchar grpmerge grp grpcnt grpwin grpsame grpconst grpfix grpequal grpsets grpcoll grpbpchar grphash grpcoll grpcollwin grpbpchar grpfix
permutation spill
