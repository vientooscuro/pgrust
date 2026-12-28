# A sorted set operation over an empty left side: its right side is never read, its one-time conditions included. One whose
# sides are DISTINCT and whose right side may raise is planned another way. The expected output is what PostgreSQL 19 printed.

setup
{
  CREATE TABLE sel_s(id int, g int); INSERT INTO sel_s SELECT i, i % 3 FROM generate_series(1, 8) i;
  CREATE TABLE sel_t(id int); INSERT INTO sel_t SELECT i FROM generate_series(1, 5) i;
  ANALYZE sel_s; ANALYZE sel_t;
}

teardown
{
  DROP TABLE sel_s, sel_t;
}

session s
setup		{ SET enable_hashagg = off; }
step gate	{ SELECT id FROM sel_s WHERE NULL EXCEPT SELECT id FROM sel_s WHERE 1 / (SELECT id - 1 FROM sel_s WHERE id = 1) = 5; }
step set	{ SELECT id FROM sel_s WHERE id > 99 EXCEPT SELECT id FROM sel_s WHERE 1 = ANY (SELECT 1 FROM sel_t); }
step lazy	{ SELECT id FROM sel_s WHERE id > 99 INTERSECT SELECT id FROM sel_s WHERE 1 = ANY (SELECT 1 / (id - 1) FROM sel_t); }
step join	{ SELECT id FROM sel_s WHERE id > 99 EXCEPT SELECT id FROM sel_s WHERE 1 = ANY (SELECT 1 FROM sel_t JOIN sel_s ON true); }
step rows	{ SELECT id FROM sel_s WHERE id > 6 EXCEPT SELECT id FROM sel_s WHERE id = 7 AND 1 = ANY (SELECT 1 FROM sel_t); }
step distinct	{ SELECT DISTINCT g FROM sel_s WHERE id > 99 EXCEPT SELECT DISTINCT o FROM JSON_TABLE(NULL, '$' COLUMNS (v int, o int)) x JOIN generate_series(1, 2) q ON q = x.v; }
step distinct2	{ RESET enable_hashagg; SELECT DISTINCT g FROM sel_s WHERE id = 7 EXCEPT SELECT DISTINCT v FROM JSON_TABLE('[1, 2]', '$[*]' COLUMNS (v int PATH '$')) x JOIN generate_series(2, 3) q ON q = x.v; }

permutation gate set lazy join rows distinct distinct2
