# When a SERIALIZABLE statement locks what it scans: as each scan starts, so one never started locks nothing, and before the
# relation is sized, so a row another transaction added meanwhile is still met. The expected output is what PostgreSQL 19
# printed.
# set_masked: a set operation whose left side is empty reads nothing of its right side.

setup
{
  CREATE TABLE sll_a(id int PRIMARY KEY, v int) WITH (autovacuum_enabled = off); INSERT INTO sll_a SELECT i, 0 FROM generate_series(1, 2000) i;
  CREATE TABLE sll_b(id int, v int) WITH (autovacuum_enabled = off); INSERT INTO sll_b SELECT i, 0 FROM generate_series(1, 2000) i; CREATE INDEX sll_b_id ON sll_b(id);
  CREATE TABLE sll_e(id int, v int) WITH (autovacuum_enabled = off);
  CREATE TABLE sll_own(id int PRIMARY KEY, v int); INSERT INTO sll_own VALUES (1, 0);
  CREATE FUNCTION sll_wait() RETURNS int LANGUAGE plpgsql VOLATILE AS $$ BEGIN PERFORM pg_advisory_xact_lock(7); RETURN 0; END $$;
}
setup	{ VACUUM ANALYZE sll_a; }
setup	{ VACUUM ANALYZE sll_b; }

teardown
{
  DROP FUNCTION sll_wait; DROP TABLE sll_a, sll_b, sll_e, sll_own;
}

session s1
setup	{ SET enable_mergejoin = off; SET enable_bitmapscan = off; SET max_parallel_workers_per_gather = 0; }
step b1	{ BEGIN ISOLATION LEVEL SERIALIZABLE; }
step late_empty	{ SELECT sll_wait() + (SELECT count(*) FROM sll_e) FROM (SELECT sll_wait() w OFFSET 0) g WHERE g.w = 0; }
step late_grown	{ SELECT (SELECT count(*) FROM sll_a WHERE v > g.w) FROM (SELECT sll_wait() w OFFSET 0) g; }
step late_join	{ SET LOCAL enable_hashjoin = off; SELECT count(*) FROM (SELECT sll_wait() w OFFSET 0) g JOIN sll_e e ON e.id > g.w; }
step empty	{ SELECT count(*) FROM sll_e; }
step nl_unread	{ SET LOCAL enable_hashjoin = off; SELECT count(*) FROM sll_e JOIN (SELECT v FROM sll_b OFFSET 0) b ON true; }
step set_masked	{ SELECT count(*) FROM (SELECT id FROM sll_e EXCEPT SELECT id FROM sll_b) x; }
step sub_unread	{ SELECT CASE WHEN x > 5 THEN (SELECT count(*) FROM sll_b) END FROM (VALUES (1), (2)) t(x); }
step stops	{ SET LOCAL enable_hashjoin = off; SET LOCAL enable_seqscan = off; SELECT b.id FROM sll_b b JOIN sll_a a ON a.id = b.id WHERE b.id > 0 AND a.v + b.v = 0 AND a.id % 5 = 0 ORDER BY b.id LIMIT 2; }
step prep	{ PREPARE sll_p AS SELECT count(*) FROM sll_b; }
step exec	{ EXECUTE sll_p; }
step drop	{ DEALLOCATE sll_p; }
step locks	{ SELECT relation::regclass, locktype, count(*) FROM pg_locks WHERE mode = 'SIReadLock' AND relation::regclass::text LIKE 'sll%' AND pid = pg_backend_pid() GROUP BY relation, locktype ORDER BY relation::regclass::text COLLATE "C", locktype; }
step w1	{ UPDATE sll_own SET v = v + 1; }
step c1	{ COMMIT; }

session s2
step gate	{ BEGIN; SELECT pg_advisory_xact_lock(7); }
step open	{ COMMIT; }

session s3
step b3	{ BEGIN ISOLATION LEVEL SERIALIZABLE; SELECT v FROM sll_own; }
step fill	{ INSERT INTO sll_e SELECT i, 0 FROM generate_series(1, 500) i; }
step grow	{ INSERT INTO sll_a SELECT i, 1 FROM generate_series(3001, 4000) i; }
step c3	{ COMMIT; }

permutation b1 empty locks c1
permutation b1 nl_unread locks c1
permutation b1 set_masked locks c1
permutation b1 sub_unread locks c1
permutation b1 stops locks c1
permutation prep b1 exec locks c1 b1 locks exec locks c1 drop

permutation gate b1 late_empty b3 fill c3 open w1 c1
permutation gate b1 late_empty b3 fill open w1 c1 c3
permutation gate b1 late_grown b3 grow c3 open w1 c1
permutation gate b1 late_grown b3 grow open w1 c1 c3
permutation gate b1 late_join b3 fill c3 open w1 c1
permutation gate b1 late_join b3 fill open w1 c1 c3
