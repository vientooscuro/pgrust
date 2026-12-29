# A walk over a table's rows ends with them, so a plan that reads it first may stand in for one Gravity refuses: a tree
# joined by a pattern, under a LEFT JOIN, a sort and a LIMIT. CTEs that read each other twice are looked through once.
# The expected output is what PostgreSQL 19 printed.

setup
{
  CREATE TABLE rwj_cat(id int PRIMARY KEY, parent int, prefix text);
  INSERT INTO rwj_cat SELECT i, CASE WHEN i > 1 THEN i / 3 + (i < 3)::int END, 'p' || i % 37 FROM generate_series(1, 400) i;
  CREATE INDEX ON rwj_cat(parent);
  CREATE TABLE rwj_items(id int PRIMARY KEY, path text, nm text);
  INSERT INTO rwj_items SELECT i, 'p' || i % 41 || 'z' || i, CASE WHEN i % 5 > 0 THEN 'n' || i % 9 END FROM generate_series(1, 20000) i;
  CREATE TABLE rwj_none(id int);
  ANALYZE rwj_cat; ANALYZE rwj_items; ANALYZE rwj_none;
}

teardown
{
  DROP TABLE rwj_cat, rwj_items, rwj_none;
}

session s
setup		{ SET statement_timeout = '60s'; }
step like	{ WITH RECURSIVE t AS (SELECT id, prefix, parent, 0 l FROM rwj_cat WHERE parent IS NULL UNION ALL SELECT c.id, c.prefix, c.parent, t.l + 1 FROM rwj_cat c JOIN t ON c.parent = t.id) SELECT i.id, t.l, i.nm FROM t JOIN rwj_items i ON i.path LIKE t.prefix || '%' ORDER BY i.id, t.l LIMIT 7; }
step left_like	{ WITH RECURSIVE t AS (SELECT id, prefix, parent, 0 l FROM rwj_cat WHERE parent IS NULL UNION ALL SELECT c.id, c.prefix, c.parent, t.l + 1 FROM rwj_cat c JOIN t ON c.parent = t.id) SELECT i.id, count(t.id), max(t.l) FROM rwj_items i LEFT JOIN t ON i.path LIKE t.prefix || '%' WHERE i.id < 6 GROUP BY i.id ORDER BY 1; }
step chain	{ WITH RECURSIVE r(id, l) AS (SELECT 1, 0 UNION ALL SELECT id, l FROM r), w0 AS MATERIALIZED (SELECT 1 x), w1 AS MATERIALIZED (SELECT a.x FROM w0 a, w0 b), w2 AS MATERIALIZED (SELECT a.x FROM w1 a, w1 b), w3 AS MATERIALIZED (SELECT a.x FROM w2 a, w2 b), w4 AS MATERIALIZED (SELECT a.x FROM w3 a, w3 b), w5 AS MATERIALIZED (SELECT a.x FROM w4 a, w4 b), w6 AS MATERIALIZED (SELECT a.x FROM w5 a, w5 b), w7 AS MATERIALIZED (SELECT a.x FROM w6 a, w6 b), w8 AS MATERIALIZED (SELECT a.x FROM w7 a, w7 b), w9 AS MATERIALIZED (SELECT a.x FROM w8 a, w8 b), w10 AS MATERIALIZED (SELECT a.x FROM w9 a, w9 b), w11 AS MATERIALIZED (SELECT a.x FROM w10 a, w10 b), w12 AS MATERIALIZED (SELECT a.x FROM w11 a, w11 b), w13 AS MATERIALIZED (SELECT a.x FROM w12 a, w12 b), w14 AS MATERIALIZED (SELECT a.x FROM w13 a, w13 b), w15 AS MATERIALIZED (SELECT a.x FROM w14 a, w14 b), w16 AS MATERIALIZED (SELECT a.x FROM w15 a, w15 b), w17 AS MATERIALIZED (SELECT a.x FROM w16 a, w16 b), w18 AS MATERIALIZED (SELECT a.x FROM w17 a, w17 b), w19 AS MATERIALIZED (SELECT a.x FROM w18 a, w18 b), w20 AS MATERIALIZED (SELECT a.x FROM w19 a, w19 b), w21 AS MATERIALIZED (SELECT a.x FROM w20 a, w20 b), w22 AS MATERIALIZED (SELECT a.x FROM w21 a, w21 b), w23 AS MATERIALIZED (SELECT a.x FROM w22 a, w22 b), w24 AS MATERIALIZED (SELECT a.x FROM w23 a, w23 b), w25 AS MATERIALIZED (SELECT a.x FROM w24 a, w24 b), w26 AS MATERIALIZED (SELECT a.x FROM w25 a, w25 b), w27 AS MATERIALIZED (SELECT a.x FROM w26 a, w26 b), w28 AS MATERIALIZED (SELECT a.x FROM w27 a, w27 b), w29 AS MATERIALIZED (SELECT a.x FROM w28 a, w28 b), w30 AS MATERIALIZED (SELECT a.x FROM w29 a, w29 b) SELECT o.id, w30.x FROM rwj_none o JOIN w30 ON w30.x = o.id LEFT JOIN r ON r.id = o.id; }

permutation like left_like chain
