# Index scans and rewrites that lost rows: jsonpath over GIN, points about EPSILON from an SP-GiST centroid, a KNN scan's row
# positions, an update rolled back to a savepoint before CLUSTER, BRIN distances that overflow.

setup
{
 CREATE TABLE gj (j jsonb); INSERT INTO gj VALUES ('"a scalar"'), (jsonb_build_object('age', 25)), (jsonb_build_object('bad', false, 'coauthors', 98)), (jsonb_build_object('bad', true, 'coauthors', 98)), (jsonb_build_object('bad', true, 'coauthors', 1)); CREATE INDEX gj_o ON gj USING gin (j); 
 CREATE TABLE gp (LIKE gj); INSERT INTO gp SELECT * FROM gj; CREATE INDEX gp_i ON gp USING gin (j jsonb_path_ops);
 CREATE TABLE qp (p point); INSERT INTO qp SELECT point(i, 5) FROM generate_series(1, 300) i; CREATE INDEX qp_i ON qp USING spgist (p);
 CREATE TABLE tri (id int, p polygon); INSERT INTO tri SELECT g, polygon(('((' || g || ',' || g || '),(' || g+9 || ',' || g || '),(' || g+9 || ',' || g+9 || '))')::text) FROM generate_series(1, 3000) g; CREATE INDEX tri_i ON tri USING gist (p);
 CREATE TABLE bo (n numeric);
}
setup
{
 VACUUM ANALYZE gj;
}
setup
{
 VACUUM ANALYZE gp;
}
setup
{
 VACUUM ANALYZE qp;
}
setup
{
 VACUUM ANALYZE tri;
}

teardown
{
 DROP TABLE gj, gp, qp, tri, bo;
}

session s1
step index	{ SET enable_seqscan = off; }
step gin_scalar	{ SELECT count(*) FROM gj WHERE j @@ 'strict $ == "a scalar"'; SELECT count(*) FROM gp WHERE j @? 'strict $ ? (@ == "a scalar")'; }
step gin_method	{ SELECT count(*) FROM gj WHERE j @@ '$.age == "25".double()'; SELECT count(*) FROM gp WHERE j @@ '$.age == "25".double()'; }
step gin_not	{ SELECT count(*) FROM gj WHERE j @@ '!(!($.bad == false) && $.coauthors == 98)'; SELECT count(*) FROM gp WHERE j @@ '!(!($.bad == false) && $.coauthors == 98)'; }
step quad_insert	{ INSERT INTO qp VALUES (point(3, 5 + 1e-6)); INSERT INTO qp VALUES (point(114 - 5e-7, 5 + 1e-6)); }
step quad_box	{ SELECT count(*) FROM qp WHERE p <@ box(point(113.999999, 5.0000004), point(113.9999999, 5.0000016)); SELECT count(*) FROM qp WHERE p <@ box(point(0, 4.99999), point(400, 4.9999995)); }
step knn	{ SELECT ctid, p <-> point '(100,140)' AS d FROM tri ORDER BY p <-> point '(100,140)' LIMIT 3; SELECT p <-> point '(100,140)' AS d FROM tri ORDER BY p <-> point '(100,140)' LIMIT 2 FOR UPDATE; }
step brin	{ INSERT INTO bo VALUES (-repeat('9', 131072)::numeric), (repeat('9', 131072)::numeric); CREATE INDEX ON bo USING brin (n numeric_minmax_multi_ops); TRUNCATE bo; INSERT INTO bo VALUES (1), (1e500); CREATE INDEX ON bo USING brin (n numeric_minmax_multi_ops); }
step analyze_range	{ CREATE TABLE ra (r nummultirange); INSERT INTO ra VALUES (nummultirange(numrange(1e1000, 2e1000), numrange(-9e131071, 9e131071))); ANALYZE ra; DROP TABLE ra; }
step begin	{ BEGIN; CREATE TABLE cu (a int PRIMARY KEY, b int); INSERT INTO cu VALUES (1, 3); }
step undone	{ SAVEPOINT s; UPDATE cu SET b = 4; ROLLBACK TO s; }
step cluster	{ CLUSTER cu USING cu_pkey; }
step commit	{ COMMIT; SELECT * FROM cu; DROP TABLE cu; }

permutation index gin_scalar gin_method gin_not quad_insert quad_box knn brin analyze_range begin undone cluster commit
