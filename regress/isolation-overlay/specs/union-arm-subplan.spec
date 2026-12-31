# A UNION ALL read per outer row, filtered by a subquery over its own column: the filter goes into every arm under one subplan
# number. An arm without a table evaluates it before its rows, and the other arms' rows were judged by that value. Expected
# output from PostgreSQL 19.
setup
{
  CREATE TABLE uas_o (k int); INSERT INTO uas_o SELECT generate_series(1, 5); INSERT INTO uas_o VALUES (NULL);
  CREATE TABLE uas_u (v int); INSERT INTO uas_u VALUES (2), (7), (NULL);
  CREATE TABLE uas_x (v int); INSERT INTO uas_x SELECT generate_series(0, 19);
  ANALYZE uas_o; ANALYZE uas_u; ANALYZE uas_x;
}
teardown { DROP TABLE uas_o, uas_u, uas_x; }

session s
step arr1 { SELECT o.k, a.v FROM uas_o o CROSS JOIN LATERAL (SELECT v FROM uas_u UNION ALL SELECT o.k) a(v) WHERE a.v = ANY (ARRAY(SELECT v FROM uas_x WHERE v <= a.v)) ORDER BY 1, 2; }
step card1 { SELECT o.k, a.v FROM uas_o o CROSS JOIN LATERAL (SELECT v FROM uas_u UNION ALL SELECT o.k) a(v) WHERE cardinality(ARRAY(SELECT v FROM uas_x WHERE v < a.v)) > 2 ORDER BY 1, 2; }
step sub1 { SELECT o.k, a.v FROM uas_o o CROSS JOIN LATERAL (SELECT v FROM uas_u UNION ALL SELECT o.k) a(v) WHERE (SELECT count(*) FROM uas_x WHERE v < a.v) BETWEEN 2 AND 6 ORDER BY 1, 2; }
step ex1 { SELECT o.k, a.v FROM uas_o o CROSS JOIN LATERAL (SELECT v FROM uas_u UNION ALL SELECT o.k) a(v) WHERE EXISTS (SELECT 1 FROM uas_x WHERE v = a.v + 1) ORDER BY 1, 2; }
step nin1 { SELECT o.k, a.v FROM uas_o o CROSS JOIN LATERAL (SELECT v FROM uas_u UNION ALL SELECT o.k) a(v) WHERE a.v NOT IN (SELECT v + 3 FROM uas_x WHERE v <> a.v) ORDER BY 1, 2; }
step two1 { SELECT o.k, a.v FROM uas_o o CROSS JOIN LATERAL (SELECT v FROM uas_u UNION ALL SELECT o.k) a(v) WHERE a.v = ANY (ARRAY(SELECT v FROM uas_x WHERE v <= a.v)) AND 3 <> ALL (ARRAY(SELECT v + 1 FROM uas_x WHERE v = a.v)) ORDER BY 1, 2; }
step call1 { SELECT o.k, a.v FROM uas_o o CROSS JOIN LATERAL (SELECT v FROM uas_u UNION ALL SELECT o.k) a(v) WHERE a.v = ANY (ARRAY(SELECT v + (random() * 0)::int FROM uas_x WHERE a.v > 2)) ORDER BY 1, 2; }
step arr2 { SELECT o.k, a.v FROM uas_o o CROSS JOIN LATERAL (SELECT o.k v UNION ALL SELECT o.k + 1) a(v) WHERE a.v = ANY (ARRAY(SELECT v FROM uas_x WHERE v <= a.v)) ORDER BY 1, 2; }
step card2 { SELECT o.k, a.v FROM uas_o o CROSS JOIN LATERAL (SELECT o.k v UNION ALL SELECT o.k + 1) a(v) WHERE cardinality(ARRAY(SELECT v FROM uas_x WHERE v < a.v)) > 2 ORDER BY 1, 2; }
step sub2 { SELECT o.k, a.v FROM uas_o o CROSS JOIN LATERAL (SELECT o.k v UNION ALL SELECT o.k + 1) a(v) WHERE (SELECT count(*) FROM uas_x WHERE v < a.v) BETWEEN 2 AND 6 ORDER BY 1, 2; }
step ex2 { SELECT o.k, a.v FROM uas_o o CROSS JOIN LATERAL (SELECT o.k v UNION ALL SELECT o.k + 1) a(v) WHERE EXISTS (SELECT 1 FROM uas_x WHERE v = a.v + 1) ORDER BY 1, 2; }
step nin2 { SELECT o.k, a.v FROM uas_o o CROSS JOIN LATERAL (SELECT o.k v UNION ALL SELECT o.k + 1) a(v) WHERE a.v NOT IN (SELECT v + 3 FROM uas_x WHERE v <> a.v) ORDER BY 1, 2; }
step two2 { SELECT o.k, a.v FROM uas_o o CROSS JOIN LATERAL (SELECT o.k v UNION ALL SELECT o.k + 1) a(v) WHERE a.v = ANY (ARRAY(SELECT v FROM uas_x WHERE v <= a.v)) AND 3 <> ALL (ARRAY(SELECT v + 1 FROM uas_x WHERE v = a.v)) ORDER BY 1, 2; }
step call2 { SELECT o.k, a.v FROM uas_o o CROSS JOIN LATERAL (SELECT o.k v UNION ALL SELECT o.k + 1) a(v) WHERE a.v = ANY (ARRAY(SELECT v + (random() * 0)::int FROM uas_x WHERE a.v > 2)) ORDER BY 1, 2; }
step arr3 { SELECT o.k, a.v FROM uas_o o CROSS JOIN LATERAL (SELECT o.k v UNION ALL SELECT v FROM uas_x WHERE v < 9 UNION ALL SELECT o.k * 2) a(v) WHERE a.v = ANY (ARRAY(SELECT v FROM uas_x WHERE v <= a.v)) ORDER BY 1, 2; }
step card3 { SELECT o.k, a.v FROM uas_o o CROSS JOIN LATERAL (SELECT o.k v UNION ALL SELECT v FROM uas_x WHERE v < 9 UNION ALL SELECT o.k * 2) a(v) WHERE cardinality(ARRAY(SELECT v FROM uas_x WHERE v < a.v)) > 2 ORDER BY 1, 2; }
step sub3 { SELECT o.k, a.v FROM uas_o o CROSS JOIN LATERAL (SELECT o.k v UNION ALL SELECT v FROM uas_x WHERE v < 9 UNION ALL SELECT o.k * 2) a(v) WHERE (SELECT count(*) FROM uas_x WHERE v < a.v) BETWEEN 2 AND 6 ORDER BY 1, 2; }
step ex3 { SELECT o.k, a.v FROM uas_o o CROSS JOIN LATERAL (SELECT o.k v UNION ALL SELECT v FROM uas_x WHERE v < 9 UNION ALL SELECT o.k * 2) a(v) WHERE EXISTS (SELECT 1 FROM uas_x WHERE v = a.v + 1) ORDER BY 1, 2; }
step nin3 { SELECT o.k, a.v FROM uas_o o CROSS JOIN LATERAL (SELECT o.k v UNION ALL SELECT v FROM uas_x WHERE v < 9 UNION ALL SELECT o.k * 2) a(v) WHERE a.v NOT IN (SELECT v + 3 FROM uas_x WHERE v <> a.v) ORDER BY 1, 2; }
step two3 { SELECT o.k, a.v FROM uas_o o CROSS JOIN LATERAL (SELECT o.k v UNION ALL SELECT v FROM uas_x WHERE v < 9 UNION ALL SELECT o.k * 2) a(v) WHERE a.v = ANY (ARRAY(SELECT v FROM uas_x WHERE v <= a.v)) AND 3 <> ALL (ARRAY(SELECT v + 1 FROM uas_x WHERE v = a.v)) ORDER BY 1, 2; }
step call3 { SELECT o.k, a.v FROM uas_o o CROSS JOIN LATERAL (SELECT o.k v UNION ALL SELECT v FROM uas_x WHERE v < 9 UNION ALL SELECT o.k * 2) a(v) WHERE a.v = ANY (ARRAY(SELECT v + (random() * 0)::int FROM uas_x WHERE a.v > 2)) ORDER BY 1, 2; }
step arr4 { SELECT o.k, a.v FROM uas_o o CROSS JOIN LATERAL (VALUES (o.k), (o.k + 2)) a(v) WHERE a.v = ANY (ARRAY(SELECT v FROM uas_x WHERE v <= a.v)) ORDER BY 1, 2; }
step card4 { SELECT o.k, a.v FROM uas_o o CROSS JOIN LATERAL (VALUES (o.k), (o.k + 2)) a(v) WHERE cardinality(ARRAY(SELECT v FROM uas_x WHERE v < a.v)) > 2 ORDER BY 1, 2; }
step sub4 { SELECT o.k, a.v FROM uas_o o CROSS JOIN LATERAL (VALUES (o.k), (o.k + 2)) a(v) WHERE (SELECT count(*) FROM uas_x WHERE v < a.v) BETWEEN 2 AND 6 ORDER BY 1, 2; }
step ex4 { SELECT o.k, a.v FROM uas_o o CROSS JOIN LATERAL (VALUES (o.k), (o.k + 2)) a(v) WHERE EXISTS (SELECT 1 FROM uas_x WHERE v = a.v + 1) ORDER BY 1, 2; }
step nin4 { SELECT o.k, a.v FROM uas_o o CROSS JOIN LATERAL (VALUES (o.k), (o.k + 2)) a(v) WHERE a.v NOT IN (SELECT v + 3 FROM uas_x WHERE v <> a.v) ORDER BY 1, 2; }
step two4 { SELECT o.k, a.v FROM uas_o o CROSS JOIN LATERAL (VALUES (o.k), (o.k + 2)) a(v) WHERE a.v = ANY (ARRAY(SELECT v FROM uas_x WHERE v <= a.v)) AND 3 <> ALL (ARRAY(SELECT v + 1 FROM uas_x WHERE v = a.v)) ORDER BY 1, 2; }
step call4 { SELECT o.k, a.v FROM uas_o o CROSS JOIN LATERAL (VALUES (o.k), (o.k + 2)) a(v) WHERE a.v = ANY (ARRAY(SELECT v + (random() * 0)::int FROM uas_x WHERE a.v > 2)) ORDER BY 1, 2; }
step arr5 { SELECT o.k, a.v FROM uas_o o CROSS JOIN LATERAL (SELECT v FROM uas_u UNION ALL (VALUES (o.k), (3))) a(v) WHERE a.v = ANY (ARRAY(SELECT v FROM uas_x WHERE v <= a.v)) ORDER BY 1, 2; }
step card5 { SELECT o.k, a.v FROM uas_o o CROSS JOIN LATERAL (SELECT v FROM uas_u UNION ALL (VALUES (o.k), (3))) a(v) WHERE cardinality(ARRAY(SELECT v FROM uas_x WHERE v < a.v)) > 2 ORDER BY 1, 2; }
step sub5 { SELECT o.k, a.v FROM uas_o o CROSS JOIN LATERAL (SELECT v FROM uas_u UNION ALL (VALUES (o.k), (3))) a(v) WHERE (SELECT count(*) FROM uas_x WHERE v < a.v) BETWEEN 2 AND 6 ORDER BY 1, 2; }
step ex5 { SELECT o.k, a.v FROM uas_o o CROSS JOIN LATERAL (SELECT v FROM uas_u UNION ALL (VALUES (o.k), (3))) a(v) WHERE EXISTS (SELECT 1 FROM uas_x WHERE v = a.v + 1) ORDER BY 1, 2; }
step nin5 { SELECT o.k, a.v FROM uas_o o CROSS JOIN LATERAL (SELECT v FROM uas_u UNION ALL (VALUES (o.k), (3))) a(v) WHERE a.v NOT IN (SELECT v + 3 FROM uas_x WHERE v <> a.v) ORDER BY 1, 2; }
step two5 { SELECT o.k, a.v FROM uas_o o CROSS JOIN LATERAL (SELECT v FROM uas_u UNION ALL (VALUES (o.k), (3))) a(v) WHERE a.v = ANY (ARRAY(SELECT v FROM uas_x WHERE v <= a.v)) AND 3 <> ALL (ARRAY(SELECT v + 1 FROM uas_x WHERE v = a.v)) ORDER BY 1, 2; }
step call5 { SELECT o.k, a.v FROM uas_o o CROSS JOIN LATERAL (SELECT v FROM uas_u UNION ALL (VALUES (o.k), (3))) a(v) WHERE a.v = ANY (ARRAY(SELECT v + (random() * 0)::int FROM uas_x WHERE a.v > 2)) ORDER BY 1, 2; }
step target { SELECT o.k, a.v, ARRAY(SELECT v FROM uas_x WHERE v < a.v ORDER BY 1) FROM uas_o o CROSS JOIN LATERAL (SELECT o.k v UNION ALL SELECT v FROM uas_x WHERE v < 9 UNION ALL SELECT o.k * 2) a(v) WHERE a.v = ANY (ARRAY(SELECT v FROM uas_x WHERE v <= a.v)) ORDER BY 1, 2; }
step joined { SELECT o.k, a.v FROM uas_o o JOIN (SELECT v FROM uas_u UNION ALL SELECT 3) a(v) ON a.v = ANY (ARRAY(SELECT v FROM uas_x WHERE v <= a.v + o.k)) ORDER BY 1, 2; }
step plain { SELECT a.v FROM (SELECT v FROM uas_u UNION ALL SELECT 3) a(v) WHERE a.v = ANY (ARRAY(SELECT v FROM uas_x WHERE v <= a.v)) ORDER BY 1; }
step nl { SET enable_hashjoin = off; SET enable_memoize = off; SET enable_material = off; }

permutation arr1 card1 sub1 ex1 nin1 two1 call1 arr2 card2 sub2 ex2 nin2 two2 call2 arr3 card3 sub3 ex3 nin3 two3 call3 arr4 card4 sub4 ex4 nin4 two4 call4 arr5 card5 sub5 ex5 nin5 two5 call5 target joined plain nl arr1 card1 sub1 ex1 nin1 two1 call1 arr2 card2 sub2 ex2 nin2 two2 call2 arr3 card3 sub3 ex3 nin3 two3 call3 arr4 card4 sub4 ex4 nin4 two4 call4 arr5 card5 sub5 ex5 nin5 two5 call5 target joined plain
