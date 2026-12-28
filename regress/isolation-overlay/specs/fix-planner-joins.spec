# Joins and pruning that returned wrong rows, raised an internal error or stopped the server: each step is named by the rule it
# holds. The queries are PostgreSQL's own tests of the fixes in 18.7 and 19 (join.sql, memoize.sql, partition_prune.sql,
# partition_join.sql, subselect.sql).

setup
{
 CREATE TABLE i4 (f1 int); INSERT INTO i4 VALUES (0), (123456), (-123456), (2147483647), (-2147483647);
 CREATE TABLE i8 (q1 int8, q2 int8); INSERT INTO i8 VALUES (123, 456), (123, 4567890123456789), (4567890123456789, 123), (4567890123456789, 4567890123456789), (4567890123456789, -4567890123456789);
 CREATE TABLE tk (unique1 int, ten int, twenty int, hundred int); INSERT INTO tk SELECT g, g % 10, g % 20, g % 100 FROM generate_series(0, 9999) g;
 CREATE UNIQUE INDEX tk_u ON tk (unique1); CREATE INDEX tk_h ON tk (hundred);
}
setup
{
 CREATE TABLE one (f1 int); INSERT INTO one VALUES (1);
 CREATE TABLE z1 (f1 int PRIMARY KEY); CREATE TABLE z2 (f2 int PRIMARY KEY); CREATE TABLE z3 (f3 int PRIMARY KEY); INSERT INTO z1 VALUES (53); INSERT INTO z2 VALUES (53);
 CREATE TABLE items (id text, owner text); INSERT INTO items VALUES ('item1', 'alice'); CREATE TABLE follows (item_id text, user_id text, UNIQUE (user_id, item_id));
 CREATE TABLE da (a int); INSERT INTO da VALUES (1), (2); CREATE TABLE dg (id int); INSERT INTO dg VALUES (1), (2);
 CREATE TABLE mp (a int, b int) PARTITION BY RANGE (a, b); CREATE TABLE mp1 PARTITION OF mp FOR VALUES FROM (1, 4) TO (1, 7); CREATE TABLE mp2 PARTITION OF mp FOR VALUES FROM (1, 7) TO (3, 8); CREATE TABLE mpd PARTITION OF mp DEFAULT; INSERT INTO mp VALUES (1, 5), (1, 9), (2, 1), (9, 9);
 CREATE TABLE mx (a int, b int) PARTITION BY RANGE (a, b); CREATE TABLE mxd PARTITION OF mx DEFAULT; CREATE TABLE mx1 PARTITION OF mx FOR VALUES FROM (13, 0) TO (19, MAXVALUE); INSERT INTO mx VALUES (15, 1), (32, 5), (25, 3), (19, 7);
 CREATE TABLE mn (a int, b int) PARTITION BY RANGE (a, b); CREATE TABLE mnd PARTITION OF mn DEFAULT; CREATE TABLE mn1 PARTITION OF mn FOR VALUES FROM (13, MINVALUE) TO (19, 5); INSERT INTO mn VALUES (5, 7), (13, 2), (15, 1);
 CREATE TABLE ap (id int) PARTITION BY RANGE (id); CREATE TABLE ap0 PARTITION OF ap FOR VALUES FROM (0) TO (1); CREATE TABLE ap1 PARTITION OF ap FOR VALUES FROM (1) TO (2);
 CREATE TABLE p1 (a int, b int, c varchar) PARTITION BY RANGE (a); CREATE TABLE p1a PARTITION OF p1 FOR VALUES FROM (0) TO (250); CREATE TABLE p1b PARTITION OF p1 FOR VALUES FROM (250) TO (600); INSERT INTO p1 SELECT i, i % 25, to_char(i, 'FM0000') FROM generate_series(0, 599) i WHERE i % 2 = 0; CREATE INDEX ON p1 (a);
 CREATE TABLE p2 (a int, b int, c varchar) PARTITION BY RANGE (b); CREATE TABLE p2a PARTITION OF p2 FOR VALUES FROM (0) TO (250); CREATE TABLE p2b PARTITION OF p2 FOR VALUES FROM (250) TO (600); INSERT INTO p2 SELECT i % 25, i, to_char(i, 'FM0000') FROM generate_series(0, 599) i WHERE i % 3 = 0; CREATE INDEX ON p2 (b);
 CREATE TABLE mt (a int, b int, c text); INSERT INTO mt VALUES (1, 10, 'tgt1'), (2, 20, 'tgt2'); CREATE TABLE ms (a int, b int, c text NOT NULL); INSERT INTO ms VALUES (1, 2, 'src1'); CREATE TABLE ms2 (LIKE ms); INSERT INTO ms2 VALUES (1, 2, 'src2');
}
setup
{
 VACUUM ANALYZE i4;
}
setup
{
 VACUUM ANALYZE i8;
}
setup
{
 VACUUM ANALYZE tk;
}
setup
{
 VACUUM ANALYZE p1;
}
setup
{
 VACUUM ANALYZE p2;
}

teardown
{
 DROP TABLE i4, i8, tk, one, z1, z2, z3, items, follows, da, dg, mp, mx, mn, ap, p1, p2, mt, ms, ms2;
}

session s1
step memo_param	{ SELECT sum(c) FROM (SELECT (SELECT count(*) FROM tk t1 INNER JOIN tk t2 ON t1.unique1 = t2.hundred + t0.ten WHERE t1.twenty = t0.ten) AS c FROM tk t0 WHERE t0.unique1 < 2) s; }
step memo_point	{ SELECT sum(c) FROM (SELECT (SELECT count(*) FROM tk t1 INNER JOIN tk t2 ON t1.unique1 = t2.hundred + (t0.p <-> point '(0,0)')::int WHERE t1.twenty = (t0.p <-> point '(0,0)')::int) AS c FROM (VALUES (point '(0,0)'), (point '(1,0)')) t0(p)) s; }
step prune_prefix	{ SELECT * FROM mp WHERE a <= 1 ORDER BY a, b; }
step prune_max	{ SELECT * FROM mx WHERE a = 32 AND b >= -7; SELECT * FROM mx WHERE a >= 19 AND b >= 3 ORDER BY a, b; }
step prune_min	{ SELECT * FROM mn WHERE a = 5 AND b <= 7; SELECT * FROM mn WHERE a <= 13 AND b <= 7 ORDER BY a, b; }
step prune_subplan	{ SELECT * FROM ap WHERE id = (NULL::int IN (SELECT f1 FROM i4))::int; }
step distinct_on	{ SELECT da.* FROM da LEFT JOIN (SELECT DISTINCT ON (id) id, generate_series(1, 2) AS g FROM dg ORDER BY id) s ON da.a = s.id ORDER BY 1; }
step removed_join	{ WITH viewer AS (SELECT 'bob' AS id) SELECT count(*) FROM items LEFT JOIN follows ON follows.item_id = items.id AND follows.user_id = 'bob' LEFT JOIN viewer ON true WHERE items.owner = viewer.id; }
step cloned	{ SELECT * FROM z1 LEFT JOIN z2 ON (z1.f1 = f2) LEFT JOIN z3 ON (f2 = f3) LEFT JOIN z1 zb ON (f3 = zb.f1) WHERE z1.f1 = 53; SELECT * FROM z1 LEFT JOIN z1 zb ON (z1.f1 = zb.f1 AND zb.f1 = 53) LEFT JOIN (z3 LEFT JOIN z2 ON (f3 = f2)) ON (zb.f1 = f3); }
step wrapped	{ SET join_collapse_limit = 1; SELECT * FROM i4 t1 JOIN (i4 t2 CROSS JOIN LATERAL (SELECT q1 FROM i8 WHERE q2 < t1.f1 UNION ALL SELECT q1 FROM i8 WHERE q2 < t1.f1) s) ON t1.f1 = s.q1 + t1.f1; RESET join_collapse_limit; }
step lateral_oj	{ SELECT count(*) FROM i4 t1 LEFT JOIN (SELECT b.q1 AS bx, 1 AS one FROM i4 a LEFT JOIN i8 b ON a.f1 = b.q2) t2 ON true LEFT JOIN LATERAL (SELECT c.f1 AS cnt FROM i4 c WHERE c.f1 = t2.one OFFSET 0) t3 ON t2.bx = t3.cnt; }
step lateral_ring	{ SELECT count(*) FROM i4 t1 LEFT JOIN i4 t2 ON true, LATERAL (SELECT t2.f1 OFFSET 0) s1 LEFT JOIN i8 t3 ON s1.f1 = t3.q1, LATERAL (SELECT t3.q2 OFFSET 0) s2 WHERE s2.q2 > t1.f1; }
step anti	{ SELECT s.* FROM (VALUES (1)) AS v(z) LEFT JOIN (SELECT 123456 AS c, t1.f1 AS x FROM i4 t1 WHERE NOT EXISTS (SELECT 1 FROM tk t2 WHERE t2.unique1 = t1.f1)) s ON true WHERE s.x = s.c; }
step hidden_lateral	{ SELECT i4.f1, ss.x, i8.q1 FROM i4, LATERAL (SELECT (j IS NULL)::int FROM ((SELECT i4.f1) s LEFT JOIN (SELECT 1) v ON false) j) ss(x) LEFT JOIN i8 ON ss.x = i8.q1 ORDER BY 1; }
step nested_phv	{ SELECT ss.z FROM (SELECT 1) s1 LEFT JOIN ((SELECT 1) s2 LEFT JOIN (SELECT 1 AS x) v ON true CROSS JOIN (LATERAL (SELECT coalesce(v.x, 0) AS z, f1 FROM i4) ss CROSS JOIN LATERAL (SELECT ss.f1 OFFSET 0) g)) ON true; }
step row_sublink	{ SELECT 1 FROM ((SELECT (SELECT 1) AS x) ss1 CROSS JOIN i4) j WHERE (1, 1) IN (SELECT (j IS NULL)::int, count(*) FROM i4); }
step nulled_row	{ SELECT t23, count(*) FROM i8 t1 LEFT JOIN (i8 t2 JOIN i4 t3 ON t3.f1 = 0) t23 ON (t1.q2 = t23.q1) GROUP BY t23 ORDER BY 1; SELECT i4.f1, (SELECT j::text) FROM i4 LEFT JOIN (LATERAL (SELECT i4.f1) ss(x) CROSS JOIN (SELECT 1) s2(y)) j ON (i4.f1 = 0) ORDER BY 1; }
step nest_phv	{ SELECT v.k FROM (SELECT 1) d LEFT JOIN (SELECT t1.f1, 1 FROM i4 t1, one t2 LEFT JOIN one t3 ON true) s(x, y) ON true LEFT JOIN LATERAL (SELECT s.y FROM one t4) v(k) ON true WHERE v.k > s.x; }
step sort_lateral	{ SET enable_hashjoin = off; SET enable_nestloop = off; SELECT * FROM i4 t1 LEFT JOIN LATERAL (SELECT t1.f1 FROM i4 t3 WHERE t3.f1 = 0) s(x) ON true JOIN i4 t2 ON -s.x = t2.f1 WHERE t1.f1 = 123456; RESET enable_hashjoin; RESET enable_nestloop; }
step child_phv	{ SET enable_partitionwise_join = on; SET enable_hashjoin = off; SET enable_mergejoin = off; SELECT t1.a, t1.c, t2.b, t2.c FROM p1 t1 LEFT JOIN (SELECT b, COALESCE(c, 'x') AS c FROM p2 WHERE a = 0) t2 ON t1.a = t2.b WHERE t1.c = t2.c ORDER BY t1.a, t2.b; RESET enable_hashjoin; RESET enable_mergejoin; RESET enable_partitionwise_join; }
step full_const	{ SELECT * FROM (i4 a CROSS JOIN i4 b) FULL JOIN i4 c ON a.f1 = b.f1 AND a.f1 = c.f1 WHERE coalesce(a.f1, b.f1) = 0 ORDER BY b.f1; SELECT * FROM (i4 a CROSS JOIN i4 b) FULL JOIN i4 c ON a.f1 - c.f1 = b.f1 AND a.f1 = c.f1 WHERE coalesce(a.f1 - c.f1, b.f1) = 123456 ORDER BY a.f1; }
step merge_source	{ BEGIN; MERGE INTO mt t USING (ms s JOIN ms2 s2 ON s.a = s2.a) ON s.a = t.a WHEN MATCHED THEN UPDATE SET b = s.b WHEN NOT MATCHED BY SOURCE THEN DELETE RETURNING merge_action(), s.c, s2.c AS c2, s.c IS NULL AS c_null, s2.c IS NULL c2_null, t.*; ROLLBACK; }

permutation memo_param memo_point prune_prefix prune_max prune_min prune_subplan distinct_on removed_join cloned wrapped lateral_oj lateral_ring anti hidden_lateral nested_phv row_sublink nulled_row nest_phv sort_lateral child_phv full_const merge_source
