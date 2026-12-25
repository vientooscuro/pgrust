# A write or row lock beside a subquery, function or VALUES list, whose row
# PostgreSQL carries as a copy: its recheck of a concurrently updated row takes
# the row as it was, never running the subquery again. Here a recheck does so
# where the subquery's scan can read the stored row (unnest, off, elems, rows,
# expr, hashed, merged, jsons, list, listl, listw, nulls, two, gated, pair, a
# cursor's rows, and the merges) and is refused where it cannot: a LATERAL
# subquery run again per outer row (agg, group, del), a lock's outer-joined
# LATERAL row (left) and a plain scan read through a Materialize (loose,
# spooled). The refusal comes where the recheck reaches the subquery: a changed
# row that its own quals drop is dropped (the steps ending in _w), and nothing
# is refused without a conflict or under a transaction
# snapshot. PostgreSQL's answers where this one refuses: agg and group write
# 403 (row 2), del returns row 2 with the sum 403, and the locks hand on row 2
# with the subquery's two rows as they were.
#
# The g_ steps lock beside a LATERAL row with a gate, a WHERE over the outer row
# alone: false (some, none) or NULL for a row, it drops the row, it runs once per
# outer row (call), and it raises (raise). A recheck takes the row as stored and
# never runs the gate again, whatever the new version would give (low, new).

setup
{
  CREATE TABLE lcr_a (id int PRIMARY KEY, k int, t text);
  CREATE TABLE lcr_b (k int, v int);
  INSERT INTO lcr_a SELECT g, g, '' FROM generate_series(1, 3) g;
  INSERT INTO lcr_b SELECT g, 100 * g + j FROM generate_series(1, 13) g, generate_series(1, 2) j;
  CREATE FUNCTION lcr_call(i int) RETURNS int LANGUAGE plpgsql VOLATILE AS $$
    BEGIN RAISE NOTICE 'call %', i; RETURN i; END $$;
}
setup { VACUUM ANALYZE lcr_a; }
setup { VACUUM ANALYZE lcr_b; }

teardown { DROP FUNCTION lcr_call; DROP TABLE lcr_a, lcr_b; }

session s1
step b1     { BEGIN; }
step touch  { UPDATE lcr_a SET t = 'touched' WHERE id = 2; }
step move   { UPDATE lcr_a SET k = 12 WHERE id = 2; }
step far    { UPDATE lcr_a SET k = 50 WHERE id = 2; }
step c1     { COMMIT; }
step rb1    { ROLLBACK; }

session s2
step b2     { BEGIN; }
step b2m    { BEGIN; SET LOCAL enable_hashjoin = off; SET LOCAL enable_nestloop = off; }
step b2n    { BEGIN; SET LOCAL enable_hashjoin = off; SET LOCAL enable_mergejoin = off; }
step ser2   { BEGIN ISOLATION LEVEL SERIALIZABLE; }
step agg    { UPDATE lcr_a a SET t = y.s::text FROM lcr_a z, LATERAL (SELECT sum(v) s FROM lcr_b b WHERE b.k = z.k) y WHERE z.id = a.id RETURNING a.id, a.k, a.t; }
step group  { UPDATE lcr_a a SET t = y.s::text FROM lcr_a z, LATERAL (SELECT k, sum(v) s FROM lcr_b b WHERE b.k = z.k GROUP BY k) y WHERE z.id = a.id RETURNING a.id, a.k, a.t; }
step del    { DELETE FROM lcr_a a USING lcr_a z, LATERAL (SELECT sum(v) s FROM lcr_b b WHERE b.k = z.k) y WHERE z.id = a.id AND y.s > 0 RETURNING a.id, a.k, y.s; }
step unnest { UPDATE lcr_a a SET t = u.x::text FROM lcr_a z, LATERAL unnest(ARRAY[z.k, z.k + 400]) u(x) WHERE z.id = a.id AND u.x > 400 RETURNING a.id, a.k, a.t; }
step off    { UPDATE lcr_a a SET t = y.v::text FROM lcr_a z, LATERAL (SELECT v FROM lcr_b b WHERE b.k = z.k OFFSET 0) y WHERE z.id = a.id AND y.v % 2 = 0 RETURNING a.id, a.k, a.t; }
step elems  { UPDATE lcr_a a SET t = u.x::text FROM lcr_a z, LATERAL jsonb_array_elements(jsonb_build_array(z.k, z.k + 400)) u(x) WHERE z.id = a.id AND u.x::int > 400 RETURNING a.id, a.k, a.t, u.x; }
step rows   { SELECT a.id, a.k, y.v FROM lcr_a a, LATERAL (SELECT v FROM lcr_b b WHERE b.k = a.k OFFSET 0) y FOR UPDATE OF a; }
step loose  { SELECT a.id, a.k, y.v FROM lcr_a a, LATERAL (SELECT v FROM lcr_b b WHERE b.k = 2 OFFSET 0) y ORDER BY a.id, y.v FOR UPDATE OF a; }
step hashed { SELECT a.id, a.k, y.v FROM lcr_a a JOIN (SELECT v FROM lcr_b b OFFSET 0) y ON y.v = 100 * a.k + 1 ORDER BY a.id FOR UPDATE OF a; }
step jsons  { SELECT a.id, a.k, y.x, y.x::text AS xt FROM lcr_a a JOIN (SELECT k, to_jsonb(v) AS x FROM lcr_b b OFFSET 0) y ON y.k = a.id AND y.x::int % 2 = 0 ORDER BY a.id FOR UPDATE OF a; }
step merged { SELECT a.id, a.k, y.s FROM lcr_a a JOIN (SELECT k, sum(v) s FROM lcr_b b GROUP BY k) y ON y.k = a.id ORDER BY a.id FOR UPDATE OF a; }
step spooled { SELECT a.id, a.k, y.v FROM lcr_a a LEFT JOIN (SELECT k, v FROM lcr_b b OFFSET 0) y ON y.k = a.id FOR UPDATE OF a; }
step left   { SELECT a.id, a.k, y.v FROM lcr_a a LEFT JOIN LATERAL (SELECT v FROM lcr_b b WHERE b.k = a.k OFFSET 0) y ON true FOR UPDATE OF a; }
step flat   { SELECT a.id, a.k, y.v FROM lcr_a a, LATERAL (SELECT v FROM lcr_b b WHERE b.k = a.k) y FOR UPDATE OF a; }
step expr   { SELECT a.id, a.k, a.t, y.x FROM lcr_a a, LATERAL (SELECT a.k + 1 AS x OFFSET 0) y FOR UPDATE OF a; }
step list   { SELECT a.id, a.k, y.x, y.n FROM lcr_a a JOIN (VALUES (1, 'one'), (2, 'two'), (2, 'zwei')) y(x, n) ON y.x = a.id ORDER BY a.id, y.n FOR UPDATE OF a; }
step listl  { SELECT a.id, a.k, y.x FROM lcr_a a, LATERAL (VALUES (a.k), (a.k + 1)) y(x) FOR UPDATE OF a; }
step listw  { UPDATE lcr_a a SET t = y.x::text FROM lcr_a z, LATERAL (VALUES (z.k), (z.k + 400)) y(x) WHERE z.id = a.id AND y.x > 400 RETURNING a.id, a.k, a.t; }
step gated  { SELECT a.id, a.k, a.t, y.x FROM lcr_a a, LATERAL (SELECT a.k + 1 AS x WHERE a.k > 0 OFFSET 0) y FOR UPDATE OF a; }
step pair   { SELECT a.id, a.k, z.k AS zk, y.v FROM lcr_a a JOIN lcr_a z ON z.id = a.id % 3 + 1 JOIN (SELECT k, v FROM lcr_b b WHERE v % 2 = 0 OFFSET 0) y ON y.k = a.id ORDER BY a.id FOR UPDATE OF a, z; }
step open   { DECLARE c CURSOR FOR SELECT a.id, a.k, y.v FROM lcr_a a JOIN (SELECT k, to_jsonb(v) AS v FROM lcr_b b WHERE v % 2 = 0 OFFSET 0) y ON y.k = a.id FOR UPDATE OF a; }
step one    { FETCH 1 FROM c; }
step rest   { FETCH ALL FROM c; }
step nulls  { SELECT a.id, a.k, y.v FROM lcr_a a LEFT JOIN (SELECT k, sum(v) AS v FROM lcr_b b WHERE b.k <> 2 GROUP BY k) y ON y.k = a.id ORDER BY a.id FOR UPDATE OF a; }
step two    { SELECT a.id, a.k, y.v, w.s FROM lcr_a a JOIN (SELECT k, v FROM lcr_b b WHERE v % 2 = 0 OFFSET 0) y ON y.k = a.id JOIN (SELECT k, -min(v) AS s FROM lcr_b b GROUP BY k) w ON w.k = a.id ORDER BY a.id FOR UPDATE OF a; }
step merge  { MERGE INTO lcr_a a USING (SELECT k, sum(v) AS s FROM lcr_b b WHERE k < 4 GROUP BY k) y ON y.k = a.id WHEN MATCHED THEN UPDATE SET t = y.s::text; }
step mergev { MERGE INTO lcr_a a USING (VALUES (2, 'two'), (3, 'three')) y(i, n) ON y.i = a.id WHEN MATCHED THEN UPDATE SET t = y.n; }
step rows_w { SELECT a.id, a.k, y.v FROM lcr_a a, LATERAL (SELECT v FROM lcr_b b WHERE b.k = a.k OFFSET 0) y WHERE a.k < 20 FOR UPDATE OF a; }
step left_w { SELECT a.id, a.k, y.v FROM lcr_a a LEFT JOIN LATERAL (SELECT v FROM lcr_b b WHERE b.k = a.k OFFSET 0) y ON true WHERE a.k < 20 FOR UPDATE OF a; }
step spool_w { SELECT a.id, a.k, y.v FROM lcr_a a LEFT JOIN (SELECT k, v FROM lcr_b b OFFSET 0) y ON y.k = a.id WHERE a.k < 20 FOR UPDATE OF a; }
step agg_w  { UPDATE lcr_a a SET t = y.s::text FROM lcr_a z, LATERAL (SELECT sum(v) s FROM lcr_b b WHERE b.k = z.k) y WHERE z.id = a.id AND a.k < 20 RETURNING a.id, a.k, a.t; }
step del_w  { DELETE FROM lcr_a a USING lcr_a z, LATERAL (SELECT sum(v) s FROM lcr_b b WHERE b.k = z.k) y WHERE z.id = a.id AND a.k < 20 RETURNING a.id, a.k, y.s; }
step g_some    { SELECT a.id, a.k, a.t, y.x FROM lcr_a a, LATERAL (SELECT a.k + 1 AS x WHERE a.k > 2 OFFSET 0) y FOR UPDATE OF a; }
step g_none    { SELECT a.id, a.k, a.t, y.x FROM lcr_a a, LATERAL (SELECT a.k + 1 AS x WHERE a.k > 100 OFFSET 0) y FOR UPDATE OF a; }
step g_null    { SELECT a.id, a.k, a.t, y.x FROM lcr_a a, LATERAL (SELECT a.k + 1 AS x WHERE NULLIF(a.k, 2) > 0 OFFSET 0) y FOR UPDATE OF a; }
step g_call    { SELECT a.id, a.k, a.t, y.x FROM lcr_a a, LATERAL (SELECT a.k + 1 AS x WHERE lcr_call(a.k) > 1 OFFSET 0) y FOR UPDATE OF a; }
step g_raise   { SELECT a.id, a.k, a.t, y.x FROM lcr_a a, LATERAL (SELECT a.k + 1 AS x WHERE 10 / (a.k - 3) < 0 OFFSET 0) y FOR UPDATE OF a; }
step g_low     { SELECT a.id, a.k, a.t, y.x FROM lcr_a a, LATERAL (SELECT a.k + 1 AS x WHERE a.k < 20 OFFSET 0) y FOR UPDATE OF a; }
step g_new     { SELECT a.id, a.k, a.t, y.x FROM lcr_a a, LATERAL (SELECT a.k + 1 AS x WHERE 10 / (a.k - 50) <= 0 OFFSET 0) y FOR UPDATE OF a; }
step look   { SELECT * FROM lcr_a ORDER BY id; }
step c2     { COMMIT; }

permutation b2 agg look c2
permutation b2 group look c2
permutation b2 del look c2
permutation b2 rows c2
permutation b2 left c2
permutation b1 touch b2 agg rb1 look c2
permutation b1 touch b2 rows rb1 c2
permutation b1 touch b2 agg c1 c2 look
permutation b1 move b2 agg c1 c2 look
permutation b1 touch b2 group c1 c2 look
permutation b1 touch b2 del c1 c2 look
permutation b2 unnest look c2
permutation b1 touch b2 unnest c1 c2 look
permutation b1 move b2 unnest c1 c2 look
permutation b1 touch b2 off c1 c2 look
permutation b1 move b2 off c1 c2 look
permutation b1 touch b2 elems c1 c2 look
permutation b1 touch b2n elems c1 c2 look
permutation b1 touch b2 rows c1 c2
permutation b1 touch b2 left c1 c2
permutation b2 loose c2
permutation b1 touch b2 loose c1 c2
permutation b2 hashed c2
permutation b1 touch b2 hashed c1 c2
permutation b1 move b2 hashed c1 c2
permutation b1 touch b2 jsons c1 c2
permutation b2m merged c2
permutation b1 touch b2m merged c1 c2
permutation b1 move b2m merged c1 c2
permutation b2n spooled c2
permutation b1 touch b2n spooled c1 c2
permutation b1 move b2 flat c1 c2
permutation b1 touch b2 expr c1 c2
permutation b1 move b2 expr c1 c2
permutation b1 move b2 rows c1 c2
permutation b1 touch b2 list c1 c2
permutation b1 touch b2n list c1 c2
permutation b1 touch b2 listl c1 c2
permutation b1 move b2 listl c1 c2
permutation b1 touch b2 listw c1 c2 look
permutation b1 touch b2 nulls c1 c2
permutation b1 touch b2m nulls c1 c2
permutation b1 touch b2 two c1 c2
permutation b1 touch b2 merge c1 c2 look
permutation b1 touch b2 mergev c1 c2 look
permutation b1 touch b2n mergev c1 c2 look
permutation b1 far b2 rows_w c1 c2
permutation b1 far b2 left_w c1 c2
permutation b1 far b2n spool_w c1 c2
permutation b1 far b2 agg_w c1 c2 look
permutation b1 far b2 del_w c1 c2 look
permutation b1 touch b2 agg_w c1 c2 look
permutation b1 touch b2 gated c1 c2
permutation b1 move b2 gated c1 c2
permutation b1 touch b2 pair c1 c2
permutation b1 move b2 pair c1 c2
permutation b2 g_some c2
permutation b2 g_none c2
permutation b2 g_null c2
permutation b2 g_call c2
permutation b2 g_raise c2
permutation b2 g_low c2
permutation b2 g_new c2
permutation b1 touch b2 g_some c1 c2
permutation b1 far b2 g_some c1 c2
permutation b1 touch b2 g_low c1 c2
permutation b1 far b2 g_low c1 c2
permutation b1 far b2 g_null c1 c2
permutation b1 touch b2 g_call c1 c2
permutation b1 far b2 g_call c1 c2
permutation b1 far b2 g_new c1 c2
permutation b1 far b2 g_raise c1 c2
permutation b2n open one b1 touch c1 rest c2
permutation b1 touch ser2 agg c1 c2 look
permutation b1 touch ser2 rows c1 c2
