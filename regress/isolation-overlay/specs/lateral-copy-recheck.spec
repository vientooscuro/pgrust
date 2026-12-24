# A write or row lock beside a subquery, function or VALUES list, whose row
# PostgreSQL carries as a copy: its recheck of a concurrently updated row takes
# the row as it was, never running the subquery again. Here a recheck does so
# where the subquery's scan can read the stored row (unnest, off, elems, hashed,
# merged, jsons) and is refused where it cannot: a LATERAL subquery run again per
# outer row (agg, group, del), a lock's LATERAL row (rows, left) and a plain
# scan read through a Materialize (loose, spooled). Without a conflict, and
# under a transaction snapshot, nothing is refused. PostgreSQL's answers where
# this one refuses: agg and group write 403 (row 2), del returns row 2 with the
# sum 403, and the locks hand on row 2 with the subquery's two rows as they were.

setup
{
  CREATE TABLE lcr_a (id int PRIMARY KEY, k int, t text);
  CREATE TABLE lcr_b (k int, v int);
  INSERT INTO lcr_a SELECT g, g, '' FROM generate_series(1, 3) g;
  INSERT INTO lcr_b SELECT g, 100 * g + j FROM generate_series(1, 13) g, generate_series(1, 2) j;
}
setup { VACUUM ANALYZE lcr_a; }
setup { VACUUM ANALYZE lcr_b; }

teardown { DROP TABLE lcr_a, lcr_b; }

session s1
step b1     { BEGIN; }
step touch  { UPDATE lcr_a SET t = 'touched' WHERE id = 2; }
step move   { UPDATE lcr_a SET k = 12 WHERE id = 2; }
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
permutation b1 touch ser2 agg c1 c2 look
permutation b1 touch ser2 rows c1 c2
