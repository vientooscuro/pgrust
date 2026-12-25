# A cursor over a recursive CTE read through another CTE, whose term may raise
# (an int4 addition): no program serves it row by row, so it is read ahead. The
# error of a row comes at the FETCH that reaches the row. A CTE that sorts or
# groups the recursion reads it whole at the first FETCH, under a LIMIT too.

setup
{
  CREATE TABLE cut_t (id int PRIMARY KEY, p int);
  INSERT INTO cut_t SELECT g, CASE WHEN g % 6 = 1 THEN NULL ELSE g - 1 END FROM generate_series(1, 12) g;
}
setup { VACUUM ANALYZE cut_t; }

teardown { DROP TABLE cut_t; }

session s1
setup { SET search_path = public; }
step b { BEGIN; }
step through { DECLARE c CURSOR FOR WITH RECURSIVE r AS (SELECT id, p, 1 AS n FROM cut_t WHERE p IS NULL UNION ALL SELECT t.id, t.p, r.n + 1 FROM cut_t t JOIN r ON t.p = r.id), b AS MATERIALIZED (SELECT id, n FROM r WHERE n > 1) SELECT * FROM b UNION ALL SELECT id, n FROM r; }
step scroll { DECLARE c SCROLL CURSOR FOR WITH RECURSIVE r AS (SELECT id, p, 1 AS n FROM cut_t WHERE p IS NULL UNION ALL SELECT t.id, t.p, r.n + 1 FROM cut_t t JOIN r ON t.p = r.id), b AS MATERIALIZED (SELECT id, n FROM r WHERE n > 1) SELECT * FROM b UNION ALL SELECT id, n FROM r; }
step raises { DECLARE c CURSOR FOR WITH RECURSIVE r(n) AS (SELECT 1 UNION ALL SELECT n + 1 + 0 / (n - 3) FROM r WHERE n < 9), x AS MATERIALIZED (SELECT n FROM r) SELECT n FROM x UNION ALL SELECT n FROM r; }
step limited { DECLARE c CURSOR FOR WITH RECURSIVE r AS (SELECT id, p, 1 AS n FROM cut_t WHERE p IS NULL UNION ALL SELECT t.id, t.p, r.n + 1 FROM cut_t t JOIN r ON t.p = r.id), b AS MATERIALIZED (SELECT id, n FROM r ORDER BY id) SELECT id, n FROM b LIMIT 7; }
step sorted { DECLARE c CURSOR FOR WITH RECURSIVE r AS (SELECT id, p, 1 AS n FROM cut_t WHERE p IS NULL UNION ALL SELECT t.id, t.p, r.n + 1 FROM cut_t t JOIN r ON t.p = r.id), b AS MATERIALIZED (SELECT id, n FROM r ORDER BY id) SELECT id, n FROM b; }
step sortraises { DECLARE c CURSOR FOR WITH RECURSIVE r(n) AS (SELECT 1 UNION ALL SELECT n + 1 + 0 / (n - 5) FROM r WHERE n < 9), x AS MATERIALIZED (SELECT n FROM r ORDER BY n) SELECT n FROM x LIMIT 7; }
step f2 { FETCH 2 FROM c; }
step f5 { FETCH 5 FROM c; }
step back { FETCH BACKWARD 2 FROM c; }
step all { FETCH ALL FROM c; }
step r { ROLLBACK; }
step loop { DO $$ DECLARE x record; got int := 0; BEGIN FOR x IN WITH RECURSIVE r AS (SELECT id, p, 1 AS n FROM cut_t WHERE p IS NULL UNION ALL SELECT t.id, t.p, r.n + 1 FROM cut_t t JOIN r ON t.p = r.id), b AS MATERIALIZED (SELECT id, n FROM r WHERE n > 1) SELECT * FROM b UNION ALL SELECT id, n FROM r LOOP got := got + 1; EXIT WHEN got = 4; END LOOP; RAISE NOTICE 'rows %', got; END $$; }

permutation b through f2 f2 all r
permutation b scroll f5 back all r
permutation b raises all r
permutation b limited f2 f2 all r
permutation b sorted f2 f5 all r
permutation b sortraises f2 r
permutation loop
