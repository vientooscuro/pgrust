# A wide scan probing a hash join leaves its later columns packed until a row matches. Rows with NULLs, rows written before
# an ADD COLUMN, short and long headers, matches none, one and many; builds that spill keep the probing row for later.
setup
{
 CREATE TABLE lu_wide (id int, a text, b int, c text, d numeric, e text, f int);
 INSERT INTO lu_wide SELECT g, CASE WHEN g % 3 > 0 THEN 'a' || g END, CASE WHEN g % 4 > 0 THEN g * 2 END,
  CASE WHEN g % 5 = 0 THEN NULL WHEN g % 5 = 1 THEN repeat(chr(97 + g % 26), 200 + g % 90) ELSE 'c' || g END,
  CASE WHEN g % 7 > 0 THEN g * 1.25 END, CASE WHEN g % 2 = 0 THEN 'e' || g END, g + 1 FROM generate_series(1, 3000) g;
 ALTER TABLE lu_wide ADD COLUMN h text DEFAULT 'added', ADD COLUMN i int, ADD COLUMN j text;
 INSERT INTO lu_wide SELECT g, NULL, g, repeat('w', g % 300), NULL, 'e' || g, g, CASE WHEN g % 2 = 0 THEN 'h' || g END, g * 3, 'j' || g FROM generate_series(3001, 6000) g;
 INSERT INTO lu_wide VALUES (7, 'twin', 1, repeat('x', 5000), 1, NULL, 2, NULL, NULL, 'last'), (NULL, 'no key', 1, 'c', 1, 'e', 2, 'h', 3, 'j');
 CREATE TABLE lu_big (id int, pad text);
 INSERT INTO lu_big SELECT g * 2, repeat('p', 300) FROM generate_series(1, 4000) g;
 INSERT INTO lu_big SELECT g * 10, 'again' FROM generate_series(1, 700) g;
 CREATE TABLE lu_few (id int, lab text);
 INSERT INTO lu_few VALUES (7, 'seven'), (15, 'long'), (15, 'long too'), (16, 'sixteen'), (3003, 'new'), (3003, 'new too'), (3004, 'new'), (9999, 'none'), (NULL, 'null');
 ANALYZE lu_wide, lu_big, lu_few;
}

teardown
{
 DROP TABLE lu_wide, lu_big, lu_few;
}

session s1
setup	{ SET enable_mergejoin = off; SET enable_nestloop = off; SET max_parallel_workers_per_gather = 0; }
step small	{ SET work_mem = '64kB'; SET hash_mem_multiplier = 1; }
step large	{ SET work_mem = '64MB'; }
step few	{ SELECT w.id, a, b, left(c, 6) AS c, length(c), d, e, f, h, i, j, lab FROM lu_wide w JOIN lu_few k ON k.id = w.id ORDER BY w.id, lab, a; }
step right	{ SELECT lab, a, left(c, 6) AS c, length(c), h, j FROM lu_wide w RIGHT JOIN lu_few k ON k.id = w.id ORDER BY lab, a; }
step semi	{ SELECT id, a, left(c, 6) AS c, h, j FROM lu_wide w WHERE id IN (SELECT id FROM lu_few) ORDER BY id, a; }
step whole	{ SELECT lab, md5(w::text) FROM lu_wide w JOIN lu_few k ON k.id = w.id ORDER BY 1, 2; }
step sums	{ SELECT count(*), count(a), count(b), count(c), sum(length(c)), sum(d), count(e), count(h), sum(i), count(j) FROM lu_wide w JOIN lu_big g ON g.id = w.id; }
step digest	{ SELECT md5(string_agg(concat_ws('|', w.id, coalesce(a, '-'), b, coalesce(c, '-'), d, coalesce(e, '-'), coalesce(h, '-'), i, coalesce(j, '-'), left(pad, 5)), ',' ORDER BY w.id, a, pad)) FROM lu_wide w JOIN lu_big g ON g.id = w.id; }
step sample	{ SELECT w.id, a, b, left(c, 6) AS c, d, e, h, i, j, left(pad, 5) AS pad FROM lu_wide w JOIN lu_big g ON g.id = w.id WHERE w.id % 500 = 0 OR w.id = 20 ORDER BY w.id, pad, a; }
step quals	{ SELECT w.id, a, h, j, left(pad, 5) AS pad FROM lu_wide w JOIN lu_big g ON g.id = w.id AND length(g.pad) < coalesce(w.b, 0) WHERE w.id BETWEEN 2990 AND 3010 ORDER BY 1, 5; }

permutation few right semi whole
permutation small sums digest sample quals few
permutation large sums digest sample quals
