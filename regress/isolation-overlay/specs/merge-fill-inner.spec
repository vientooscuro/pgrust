# A RIGHT or FULL merge join in a nested loop's inner side, its own outer ending early (a join side spent, a LIMIT met, a
# false one-time qual): the unmatched rows of its inner side still come. Expected output from PostgreSQL 19.

setup
{
  CREATE TABLE mfi_a(f1 int, g int); INSERT INTO mfi_a VALUES (0,1),(3,2),(-4,3),(null,4),(7,null);
  CREATE TABLE mfi_b(q1 bigint, q2 bigint); INSERT INTO mfi_b VALUES (0,3),(3,0),(7,7),(3,null),(null,-4);
  CREATE TABLE mfi_o(x int); INSERT INTO mfi_o VALUES (1);
  CREATE INDEX ON mfi_a(f1); CREATE INDEX ON mfi_b(q1); ANALYZE mfi_a; ANALYZE mfi_b; ANALYZE mfi_o;
}

teardown
{
  DROP TABLE mfi_a, mfi_b, mfi_o;
}

session s
step merge	{ SET enable_hashjoin = off; SET enable_material = off; }
step spent	{ SELECT count(*), count(a.f1) FROM mfi_a a JOIN mfi_o o ON a.f1 = o.x JOIN mfi_o u ON true FULL JOIN mfi_b b ON o.x = b.q2 JOIN mfi_o t ON true; }
step both	{ SELECT count(*), count(a.f1) FROM mfi_a a JOIN mfi_b c ON a.f1 = c.q1 JOIN mfi_o u ON true FULL JOIN mfi_b b ON c.q1 = b.q2 JOIN mfi_o t ON true; }
step lim	{ SELECT z.* FROM mfi_o t, (SELECT a.f1, b.q1 FROM (SELECT f1 FROM mfi_a ORDER BY f1 LIMIT 2) a FULL JOIN mfi_b b ON a.f1 = b.q1) z ORDER BY 1, 2; }
step right	{ SELECT z.* FROM mfi_o t, (SELECT a.f1, b.q1 FROM (SELECT f1 FROM mfi_a ORDER BY f1 LIMIT 2) a RIGHT JOIN mfi_b b ON a.f1 = b.q1) z ORDER BY 1, 2; }
step param	{ SELECT t.f1, count(*), count(z.f1) FROM mfi_a t, LATERAL (SELECT a.f1, b.q1 FROM (SELECT f1 FROM mfi_a ORDER BY f1 LIMIT (t.g % 3)) a FULL JOIN mfi_b b ON a.f1 = b.q1) z GROUP BY 1 ORDER BY 1; }
step cur	{ BEGIN; DECLARE c CURSOR FOR SELECT z.* FROM mfi_o t, (SELECT a.f1, b.q1 FROM (SELECT f1 FROM mfi_a ORDER BY f1 LIMIT 2) a FULL JOIN mfi_b b ON a.f1 = b.q1) z; FETCH 1 c; FETCH 2 c; FETCH 2 c; FETCH ALL c; COMMIT; }
step gate	{ SET enable_seqscan = off; SET enable_sort = off; SELECT v.x, z.* FROM (VALUES (3), (1)) v(x), LATERAL (SELECT a.f1, b.q1 FROM (SELECT f1 FROM mfi_a WHERE v.x = 3) a FULL JOIN mfi_b b ON a.f1 = b.q1) z ORDER BY 1, 2, 3; }

permutation merge spent both lim right param cur gate
