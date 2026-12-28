# A job queue's claim whose filter runs a SubPlan (one running job per key), inside a CTE, an IN subquery or a scalar
# subquery an UPDATE or DELETE reads: the claim rechecks a row another session changed over its newest version, the
# SubPlan among its quals.

setup
{
  CREATE TABLE cq (id int PRIMARY KEY, state text, ukey text, prio int);
  INSERT INTO cq VALUES (1, 'queued', NULL, 9), (2, 'queued', 'b', 8), (3, 'queued', 'c', 7), (4, 'queued', NULL, 6), (5, 'running', 'c', 5);
  CREATE TABLE cdone (id int, state text);
}

teardown { DROP TABLE cq, cdone; }

session s1
step b1 { BEGIN; }
step take { UPDATE cq SET state = 'running' WHERE id = 1; }
step key { UPDATE cq SET ukey = 'c' WHERE id = 2; }
step prio { UPDATE cq SET prio = 0 WHERE id = 1; }
step c1 { COMMIT; }

session s2
step cte { WITH n AS (SELECT id FROM cq q WHERE state = 'queued' AND (ukey IS NULL OR NOT EXISTS (SELECT 1 FROM cq r WHERE r.ukey = q.ukey AND r.state = 'running')) ORDER BY prio DESC LIMIT 2 FOR UPDATE) UPDATE cq SET state = 'mine' FROM n WHERE cq.id = n.id RETURNING cq.id, cq.prio; }
step skip { WITH n AS (SELECT id FROM cq q WHERE state = 'queued' AND (ukey IS NULL OR NOT EXISTS (SELECT 1 FROM cq r WHERE r.ukey = q.ukey AND r.state = 'running')) ORDER BY prio DESC LIMIT 2 FOR UPDATE SKIP LOCKED) UPDATE cq SET state = 'mine' FROM n WHERE cq.id = n.id RETURNING cq.id, cq.prio; }
step inq { UPDATE cq SET state = 'mine' WHERE id IN (SELECT id FROM cq q WHERE state = 'queued' AND (ukey IS NULL OR NOT EXISTS (SELECT 1 FROM cq r WHERE r.ukey = q.ukey AND r.state = 'running')) ORDER BY prio DESC LIMIT 2 FOR UPDATE) RETURNING id, prio; }
step one { UPDATE cq SET state = 'mine' WHERE id = (SELECT id FROM cq q WHERE state = 'queued' AND (ukey IS NULL OR NOT EXISTS (SELECT 1 FROM cq r WHERE r.ukey = q.ukey AND r.state = 'running')) ORDER BY prio DESC LIMIT 1 FOR UPDATE) RETURNING id, prio; }
step move { WITH d AS (DELETE FROM cq WHERE id IN (SELECT id FROM cq WHERE state = 'queued' ORDER BY id LIMIT 2 FOR UPDATE) RETURNING id, state) INSERT INTO cdone SELECT id, state FROM d RETURNING *; }
step rows { SELECT * FROM cq ORDER BY id; }

permutation cte rows
permutation b1 take cte c1 rows
permutation b1 key cte c1 rows
permutation b1 prio cte c1 rows
permutation b1 take skip c1 rows
permutation b1 take inq c1 rows
permutation b1 key inq c1 rows
permutation b1 take one c1 rows
permutation b1 take move c1 rows
