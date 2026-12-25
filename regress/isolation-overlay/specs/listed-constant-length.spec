# The key of a statement holds the constants of a VALUES list and of a function in FROM by their class, and tells two
# statements apart by the constants' bytes. A constant of any type stands there: a uuid, an interval or an untyped
# literal has no length of its own to read, and one taken for a varlena ran megabytes past the value or took the server
# down (a uuid that begins with 01). Pairs differ in one byte; each is asked twice in a session, then in another.
# The expected output is what PostgreSQL 19 printed.

session s1
setup		{ SET intervalstyle = 'postgres'; }
step uuid1	{ SELECT x FROM (VALUES ('01000000-0000-0000-0000-000000000001'::uuid), ('01000000-0000-0000-0000-000000000000'::uuid)) v(x) ORDER BY x; }
step uuid2	{ SELECT x FROM (VALUES ('01000000-0000-0000-0000-000000000003'::uuid), ('01000000-0000-0000-0000-000000000002'::uuid)) v(x) ORDER BY x; }
step uuid3	{ SELECT x FROM (VALUES ('05000000-0000-0000-0000-000000000001'::uuid), ('05000000-0000-0000-0000-000000000000'::uuid)) v(x) ORDER BY x; }
step uuid4	{ SELECT x FROM (VALUES ('05000000-0000-0000-0000-000000000003'::uuid), ('05000000-0000-0000-0000-000000000002'::uuid)) v(x) ORDER BY x; }
step ival1	{ SELECT x FROM (VALUES (interval '1 second'), (interval '1.000001 second')) v(x) ORDER BY x DESC; }
step ival2	{ SELECT x FROM (VALUES (interval '1 second'), (interval '1.000002 second')) v(x) ORDER BY x DESC; }
step ser1	{ SELECT count(*), max(g) FROM generate_series(timestamp '2026-01-01', timestamp '2026-01-01 00:01', interval '1 second') g; }
step ser2	{ SELECT count(*), max(g) FROM generate_series(timestamp '2026-01-01', timestamp '2026-01-01 00:01', interval '2 second') g; }
step json1	{ SELECT value FROM json_array_elements(json_build_array(json_build_object('jobId', 1))); }
step json2	{ SELECT value FROM json_array_elements(json_build_array(json_build_object('jobIe', 1))); }
step each1	{ SELECT * FROM json_each(json_build_object('name', 'a', 'title', 'b')); }
step each2	{ SELECT * FROM json_each(json_build_object('name', 'a', 'title', 'c')); }

session s2
setup		{ SET intervalstyle = 'postgres'; }
step buuid1	{ SELECT x FROM (VALUES ('01000000-0000-0000-0000-000000000001'::uuid), ('01000000-0000-0000-0000-000000000000'::uuid)) v(x) ORDER BY x; }
step buuid2	{ SELECT x FROM (VALUES ('01000000-0000-0000-0000-000000000003'::uuid), ('01000000-0000-0000-0000-000000000002'::uuid)) v(x) ORDER BY x; }
step buuid3	{ SELECT x FROM (VALUES ('05000000-0000-0000-0000-000000000001'::uuid), ('05000000-0000-0000-0000-000000000000'::uuid)) v(x) ORDER BY x; }
step buuid4	{ SELECT x FROM (VALUES ('05000000-0000-0000-0000-000000000003'::uuid), ('05000000-0000-0000-0000-000000000002'::uuid)) v(x) ORDER BY x; }
step bival1	{ SELECT x FROM (VALUES (interval '1 second'), (interval '1.000001 second')) v(x) ORDER BY x DESC; }
step bival2	{ SELECT x FROM (VALUES (interval '1 second'), (interval '1.000002 second')) v(x) ORDER BY x DESC; }
step bser1	{ SELECT count(*), max(g) FROM generate_series(timestamp '2026-01-01', timestamp '2026-01-01 00:01', interval '1 second') g; }
step bser2	{ SELECT count(*), max(g) FROM generate_series(timestamp '2026-01-01', timestamp '2026-01-01 00:01', interval '2 second') g; }
step bjson1	{ SELECT value FROM json_array_elements(json_build_array(json_build_object('jobId', 1))); }
step bjson2	{ SELECT value FROM json_array_elements(json_build_array(json_build_object('jobIe', 1))); }
step beach1	{ SELECT * FROM json_each(json_build_object('name', 'a', 'title', 'b')); }
step beach2	{ SELECT * FROM json_each(json_build_object('name', 'a', 'title', 'c')); }

permutation uuid1 uuid2 uuid3 uuid4 ival1 ival2 ser1 ser2 json1 json2 each1 each2 uuid1 uuid2 uuid3 uuid4 ival1 ival2 ser1 ser2 json1 json2 each1 each2 buuid1 buuid2 buuid3 buuid4 bival1 bival2 bser1 bser2 bjson1 bjson2 beach1 beach2
permutation beach2 beach1 bjson2 bjson1 bser2 bser1 bival2 bival1 buuid4 buuid3 buuid2 buuid1 uuid1 uuid2 uuid3 uuid4 ival1 ival2 ser1 ser2 json1 json2 each1 each2
