# A statement cancelled while it is planned (the planner's check for interrupts, in add_path) ends alone: the session goes
# on, in a block and in an EXCEPTION block too, and the locks its planning took are gone. Expected output from PostgreSQL 19.

setup
{
  CREATE TABLE pcn_a (x int, y int); INSERT INTO pcn_a SELECT i, i FROM generate_series(1, 9) i;
  CREATE INDEX pcn_i ON pcn_a (x); CREATE INDEX pcn_j ON pcn_a (y);
  CREATE FUNCTION pcn_f() RETURNS text LANGUAGE plpgsql AS $$
  BEGIN
    PERFORM count(*) FROM pcn_a t1, pcn_a t2, pcn_a t3, pcn_a t4, pcn_a t5, pcn_a t6, pcn_a t7, pcn_a t8, pcn_a t9, pcn_a t10, pcn_a t11, pcn_a t12, pcn_a t13, pcn_a t14 WHERE t1.x = t2.x AND t2.x = t3.x AND t3.x = t4.x AND t4.x = t5.x AND t5.x = t6.x AND t6.x = t7.x AND t7.x = t8.x AND t8.x = t9.x AND t9.x = t10.x AND t10.x = t11.x AND t11.x = t12.x AND t12.x = t13.x AND t13.x = t14.x;
    RETURN 'planned';
  EXCEPTION WHEN query_canceled THEN RETURN SQLSTATE || ' ' || SQLERRM;
  END $$;
  ANALYZE pcn_a;
}

teardown
{
  DROP FUNCTION pcn_f(); DROP TABLE pcn_a;
}

session s1
setup { SET geqo = off; SET join_collapse_limit = 20; SET from_collapse_limit = 20; SET statement_timeout = '300ms'; }
step slow { SELECT count(*) FROM pcn_a t1, pcn_a t2, pcn_a t3, pcn_a t4, pcn_a t5, pcn_a t6, pcn_a t7, pcn_a t8, pcn_a t9, pcn_a t10, pcn_a t11, pcn_a t12, pcn_a t13, pcn_a t14 WHERE t1.x = t2.x AND t2.x = t3.x AND t3.x = t4.x AND t4.x = t5.x AND t5.x = t6.x AND t6.x = t7.x AND t7.x = t8.x AND t8.x = t9.x AND t9.x = t10.x AND t10.x = t11.x AND t11.x = t12.x AND t12.x = t13.x AND t13.x = t14.x; }
step prepare { PREPARE p AS SELECT count(*) FROM pcn_a t1, pcn_a t2, pcn_a t3, pcn_a t4, pcn_a t5, pcn_a t6, pcn_a t7, pcn_a t8, pcn_a t9, pcn_a t10, pcn_a t11, pcn_a t12, pcn_a t13, pcn_a t14 WHERE t1.x = t2.x AND t2.x = t3.x AND t3.x = t4.x AND t4.x = t5.x AND t5.x = t6.x AND t6.x = t7.x AND t7.x = t8.x AND t8.x = t9.x AND t9.x = t10.x AND t10.x = t11.x AND t11.x = t12.x AND t12.x = t13.x AND t13.x = t14.x; }
step execute { EXECUTE p; }
step caught { SELECT pcn_f(); }
step begin { BEGIN; }
step saved { SAVEPOINT s; }
step back { ROLLBACK TO s; }
step commit { COMMIT; }
step alive { SELECT count(*) FROM pcn_a; }

session s2
step locks { SELECT count(*) FROM pg_locks l JOIN pg_class c ON c.oid = l.relation WHERE c.relname LIKE 'pcn_%'; }
step alter { SET lock_timeout = '5s'; ALTER TABLE pcn_a ADD COLUMN z int; }

permutation slow locks alter alive
permutation prepare execute execute alive locks alter
permutation caught alive locks alter caught
permutation begin alive saved slow back alive commit locks alter
