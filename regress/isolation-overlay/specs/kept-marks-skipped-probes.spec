# A hash table kept across the runs of a rerun set, probed by a RIGHT, FULL, RIGHT SEMI or RIGHT ANTI join: each run starts
# with its match marks clear, whichever of the run's pipelines opens first. An arm pruned for the row (arm), a probe never
# run because the join below it built nothing (mask: the unmatched rows alone are read), and arms that all run (arms). Expected output from PostgreSQL 19.

setup
{
  CREATE TABLE mr_o (id int); INSERT INTO mr_o VALUES (1), (2), (1), (3), (2), (7);
  CREATE TABLE mr_b (v int); INSERT INTO mr_b VALUES (1), (2), (3), (500), (5000);
  CREATE TABLE mr_p (k int, v int) PARTITION BY LIST (k);
  CREATE TABLE mr_p1 PARTITION OF mr_p FOR VALUES IN (1); CREATE TABLE mr_p2 PARTITION OF mr_p FOR VALUES IN (2); CREATE TABLE mr_p3 PARTITION OF mr_p FOR VALUES IN (3);
  INSERT INTO mr_p SELECT 1 + i % 3, i % 900 FROM generate_series(1, 3000) i;
  CREATE TABLE mr_x (v int, m int); INSERT INTO mr_x SELECT i % 900, i % 4 FROM generate_series(1, 4000) i;
  CREATE TABLE mr_e (x int); INSERT INTO mr_e VALUES (1), (2);
  ANALYZE mr_o; ANALYZE mr_b; ANALYZE mr_p; ANALYZE mr_x; ANALYZE mr_e;
}

teardown
{
  DROP TABLE mr_o, mr_b, mr_p, mr_x, mr_e;
}

session s1
setup { SET enable_mergejoin = off; SET enable_nestloop = off; SET enable_memoize = off; }
step arm_right { SELECT o.id, (SELECT count(*) * 100 + count(b.v) FROM (SELECT v FROM mr_p WHERE k = o.id) a RIGHT JOIN mr_b b ON a.v = b.v) AS n FROM mr_o o ORDER BY 1; }
step arm_semi { SELECT o.id, (SELECT count(*) * 100 + sum(b.v) FROM mr_b b WHERE EXISTS (SELECT 1 FROM (SELECT v FROM mr_p WHERE k = o.id) a WHERE a.v = b.v)) AS n FROM mr_o o ORDER BY 1; }
step arm_anti { SELECT o.id, (SELECT count(*) * 100 + sum(b.v) FROM mr_b b WHERE NOT EXISTS (SELECT 1 FROM (SELECT v FROM mr_p WHERE k = o.id) a WHERE a.v = b.v)) AS n FROM mr_o o ORDER BY 1; }
step mask_right { SELECT o.id, (SELECT count(*) * 100 + count(b.v) FROM (SELECT x.v FROM mr_x x JOIN (SELECT e.x FROM mr_e e WHERE e.x = o.id OFFSET 0) e ON e.x = x.m) a RIGHT JOIN mr_b b ON a.v = b.v) AS n FROM mr_o o ORDER BY 1; }
step mask_full { SELECT o.id, (SELECT count(*) * 100 + count(a.v) FROM (SELECT x.v FROM mr_x x JOIN (SELECT e.x FROM mr_e e WHERE e.x = o.id OFFSET 0) e ON e.x = x.m) a FULL JOIN mr_b b ON a.v = b.v) AS n FROM mr_o o ORDER BY 1; }
step mask_semi { SELECT o.id, (SELECT count(*) * 100 + sum(b.v) FROM mr_b b WHERE EXISTS (SELECT 1 FROM (SELECT x.v FROM mr_x x JOIN (SELECT e.x FROM mr_e e WHERE e.x = o.id OFFSET 0) e ON e.x = x.m) a WHERE a.v = b.v)) AS n FROM mr_o o ORDER BY 1; }
step mask_anti { SELECT o.id, (SELECT count(*) * 100 + sum(b.v) FROM mr_b b WHERE NOT EXISTS (SELECT 1 FROM (SELECT x.v FROM mr_x x JOIN (SELECT e.x FROM mr_e e WHERE e.x = o.id OFFSET 0) e ON e.x = x.m) a WHERE a.v = b.v)) AS n FROM mr_o o ORDER BY 1; }
step arms_right { SELECT o.id, (SELECT count(*) * 100 + count(b.v) FROM (SELECT v FROM mr_p WHERE v < 4 UNION ALL SELECT v FROM mr_x WHERE v > 2 UNION ALL SELECT x.v FROM mr_x x JOIN mr_e e ON e.x = x.m) a RIGHT JOIN mr_b b ON a.v = b.v) AS n FROM mr_o o ORDER BY 1; }
step arms_full { SELECT o.id, (SELECT count(*) * 100 + count(a.v) FROM (SELECT v FROM mr_p WHERE v < 4 UNION ALL SELECT v FROM mr_x WHERE v > 2 UNION ALL SELECT x.v FROM mr_x x JOIN mr_e e ON e.x = x.m) a FULL JOIN mr_b b ON a.v = b.v) AS n FROM mr_o o ORDER BY 1; }
step arms_semi { SELECT o.id, (SELECT count(*) * 100 + sum(b.v) FROM mr_b b WHERE EXISTS (SELECT 1 FROM (SELECT v FROM mr_p WHERE v < 4 UNION ALL SELECT v FROM mr_x WHERE v > 2 UNION ALL SELECT x.v FROM mr_x x JOIN mr_e e ON e.x = x.m) a WHERE a.v = b.v)) AS n FROM mr_o o ORDER BY 1; }
step arms_anti { SELECT o.id, (SELECT count(*) * 100 + sum(b.v) FROM mr_b b WHERE NOT EXISTS (SELECT 1 FROM (SELECT v FROM mr_p WHERE v < 4 UNION ALL SELECT v FROM mr_x WHERE v > 2 UNION ALL SELECT x.v FROM mr_x x JOIN mr_e e ON e.x = x.m) a WHERE a.v = b.v)) AS n FROM mr_o o ORDER BY 1; }
step arms_rows { SELECT o.id, s.* FROM mr_o o CROSS JOIN LATERAL (SELECT count(*) AS n, count(a.v) AS m, o.id AS z FROM (SELECT v FROM mr_p WHERE v < 4 UNION ALL SELECT v FROM mr_x WHERE v > 2 UNION ALL SELECT x.v FROM mr_x x JOIN mr_e e ON e.x = x.m) a FULL JOIN mr_b b ON a.v = b.v) s ORDER BY 1; }
step generic { SET plan_cache_mode = force_generic_plan; PREPARE mr_g(int) AS SELECT o.id, (SELECT count(*) * 100 + count(a.v) + 0 * o.id FROM (SELECT v FROM mr_p WHERE k = $1) a FULL JOIN mr_b b ON a.v = b.v) AS n FROM mr_o o ORDER BY 1; EXECUTE mr_g(2); EXECUTE mr_g(3); EXECUTE mr_g(9); }

permutation arm_right arm_semi arm_anti mask_right mask_full mask_semi mask_anti arms_right arms_full arms_semi arms_anti arms_rows generic
