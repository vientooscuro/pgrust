# A calendar or a counter made by a recursion and joined to tables ends by itself, so another plan of its statement may
# read it first, in a query and in an INSERT. The expected output is what PostgreSQL 19 printed.

setup
{
  CREATE TABLE rcl_t(id int PRIMARY KEY, day date, v int);
  INSERT INTO rcl_t SELECT i, date '2026-01-01' + i % 400, i % 50 FROM generate_series(1, 3000) i;
  CREATE INDEX ON rcl_t(day);
  CREATE TABLE rcl_u(id int PRIMARY KEY, d date); INSERT INTO rcl_u SELECT i, date '2026-01-01' + i FROM generate_series(1, 40) i;
  CREATE TABLE rcl_o(v bigint);
  CREATE TABLE rcl_s(id int PRIMARY KEY, ts timestamp, v int); INSERT INTO rcl_s SELECT i, timestamp '2026-01-01' + i * interval '6 hours', i % 50 FROM generate_series(1, 3000) i; CREATE INDEX ON rcl_s(ts);
  CREATE TABLE rcl_w(id int PRIMARY KEY, x int); INSERT INTO rcl_w SELECT i, i % 7 FROM generate_series(1, 60) i;
  ANALYZE rcl_t; ANALYZE rcl_u; ANALYZE rcl_s; ANALYZE rcl_w;
}

teardown
{
  DROP TABLE rcl_t, rcl_u, rcl_o, rcl_s, rcl_w;
}

session s
setup		{ SET statement_timeout = '60s'; }
step days	{ WITH ins AS (INSERT INTO rcl_o WITH RECURSIVE d AS (SELECT date '2026-01-01' x UNION ALL SELECT x + 1 FROM d WHERE x < date '2026-03-01') SELECT t.v FROM d JOIN rcl_u u ON u.d = d.x JOIN rcl_t t ON t.id = u.id RETURNING v) SELECT count(*), sum(v) FROM ins; }
step insert	{ INSERT INTO rcl_o WITH RECURSIVE d AS (SELECT date '2026-01-01' x UNION ALL SELECT (x + interval '1 month')::date FROM d WHERE x < date '2026-12-01') SELECT t.v FROM d JOIN rcl_u u ON u.d = d.x JOIN rcl_t t ON t.id = u.id; }
step big	{ INSERT INTO rcl_o WITH RECURSIVE d AS (SELECT 1::bigint x UNION ALL SELECT x + 1 FROM d WHERE x < 60) SELECT t.v FROM d JOIN rcl_u u ON u.id = d.x JOIN rcl_t t ON t.id = u.id; }
step array	{ WITH RECURSIVE d AS (SELECT 1 x, array[3, 4, 5] r UNION ALL SELECT x + 1, r[2:] FROM d WHERE cardinality(r) > 1) SELECT d.x, count(t.v), row_number() OVER (ORDER BY d.x) FROM d JOIN rcl_u u ON u.id = d.x JOIN rcl_t t ON t.id = u.id GROUP BY d.x ORDER BY 1 LIMIT 5; }
step down	{ WITH RECURSIVE d AS (SELECT 60 x UNION ALL SELECT x - 1 FROM d WHERE x > 1) SELECT d.x, count(t.v), row_number() OVER (ORDER BY d.x) FROM d JOIN rcl_u u ON u.id = d.x JOIN rcl_t t ON t.id = u.id GROUP BY d.x ORDER BY 1 LIMIT 5; }
step hours_group	{ WITH RECURSIVE d AS (SELECT timestamp '2026-01-01' x UNION ALL SELECT x + interval '1 day' FROM d WHERE x < timestamp '2026-03-01') SELECT d.x, t.v FROM d JOIN (SELECT ts k, max(v) v FROM rcl_s GROUP BY 1) t ON t.k = d.x ORDER BY 1, 2 LIMIT 9; }
step hours_join	{ WITH RECURSIVE d AS (SELECT timestamp '2026-01-01' x UNION ALL SELECT x + interval '1 day' FROM d WHERE x < timestamp '2026-03-01') SELECT d.x, t.v FROM d JOIN rcl_s t ON t.ts = d.x JOIN rcl_w w ON w.id = t.v ORDER BY 1, 2 LIMIT 9; }
step hours_count	{ WITH RECURSIVE d AS (SELECT timestamp '2026-01-01' x UNION ALL SELECT x + interval '1 day' FROM d WHERE x < timestamp '2026-03-01') SELECT count(*), sum(t.v) FROM d JOIN rcl_s t ON t.ts = d.x JOIN rcl_w w ON w.id = t.v; }
step dedup_group	{ WITH RECURSIVE d AS (SELECT 1 x UNION SELECT (x * 3) % 50 FROM d) SELECT d.x, t.v FROM d JOIN (SELECT id k, max(v) v FROM rcl_s GROUP BY 1) t ON t.k = d.x ORDER BY 1, 2 LIMIT 9; }
step dedup_join	{ WITH RECURSIVE d AS (SELECT 1 x UNION SELECT (x * 3) % 50 FROM d) SELECT d.x, t.v FROM d JOIN rcl_s t ON t.id = d.x JOIN rcl_w w ON w.id = t.v ORDER BY 1, 2 LIMIT 9; }
step dedup_count	{ WITH RECURSIVE d AS (SELECT 1 x UNION SELECT (x * 3) % 50 FROM d) SELECT count(*), sum(t.v) FROM d JOIN rcl_s t ON t.id = d.x JOIN rcl_w w ON w.id = t.v; }
step wide_group	{ WITH RECURSIVE d AS (SELECT 1 x UNION ALL SELECT x + 40000 FROM d WHERE x < 2000000) SELECT d.x, t.v FROM d JOIN (SELECT id k, max(v) v FROM rcl_s GROUP BY 1) t ON t.k = d.x ORDER BY 1, 2 LIMIT 9; }
step wide_join	{ WITH RECURSIVE d AS (SELECT 1 x UNION ALL SELECT x + 40000 FROM d WHERE x < 2000000) SELECT d.x, t.v FROM d JOIN rcl_s t ON t.id = d.x JOIN rcl_w w ON w.id = t.v ORDER BY 1, 2 LIMIT 9; }
step wide_count	{ WITH RECURSIVE d AS (SELECT 1 x UNION ALL SELECT x + 40000 FROM d WHERE x < 2000000) SELECT count(*), sum(t.v) FROM d JOIN rcl_s t ON t.id = d.x JOIN rcl_w w ON w.id = t.v; }
step values_group	{ WITH RECURSIVE d AS (SELECT 1 x UNION SELECT d.x + y FROM d, (VALUES (1), (2)) w(y) WHERE d.x < 12) SELECT d.x, t.v FROM d JOIN (SELECT id k, max(v) v FROM rcl_s GROUP BY 1) t ON t.k = d.x ORDER BY 1, 2 LIMIT 9; }
step values_join	{ WITH RECURSIVE d AS (SELECT 1 x UNION SELECT d.x + y FROM d, (VALUES (1), (2)) w(y) WHERE d.x < 12) SELECT d.x, t.v FROM d JOIN rcl_s t ON t.id = d.x JOIN rcl_w w ON w.id = t.v ORDER BY 1, 2 LIMIT 9; }
step values_count	{ WITH RECURSIVE d AS (SELECT 1 x UNION SELECT d.x + y FROM d, (VALUES (1), (2)) w(y) WHERE d.x < 12) SELECT count(*), sum(t.v) FROM d JOIN rcl_s t ON t.id = d.x JOIN rcl_w w ON w.id = t.v; }
step sum	{ SELECT count(*), sum(v) FROM rcl_o; }

permutation days insert big array down hours_group hours_join hours_count dedup_group dedup_join dedup_count wide_group wide_join wide_count values_group values_join values_count sum
