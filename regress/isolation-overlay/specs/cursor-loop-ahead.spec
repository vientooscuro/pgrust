# A PL/pgSQL loop over FETCH reads some rows before the FETCH that takes them,
# and keeps none for a FETCH backward until one asks: it runs the scan again.
# Neither may show. Rows another session changes, deletes or adds meanwhile
# stay as the cursor's snapshot has them, forward and backward; WHERE CURRENT
# OF is the row last fetched, not the last one read; under SERIALIZABLE only the
# rows fetched count as read. A FOR loop reads 10 rows, then 50 at a time: an
# error in a batch is raised before its body runs for any row of it, whatever
# another session does while the body of the batch before it waits.

setup
{
  CREATE TABLE cla_t (id int PRIMARY KEY, v int);
  INSERT INTO cla_t SELECT i, i FROM generate_series(1, 100) i;
  ANALYZE cla_t;
  CREATE FUNCTION cla_open() RETURNS void LANGUAGE plpgsql AS $$
    DECLARE c refcursor := 'c'; BEGIN OPEN c FOR SELECT id, v FROM cla_t; END $$;
  CREATE FUNCTION cla_walk() RETURNS void LANGUAGE plpgsql AS $$
    DECLARE c refcursor := 'c'; BEGIN OPEN c FOR SELECT id, v FROM cla_t WHERE id > 0 ORDER BY id; END $$;
  CREATE FUNCTION cla_next(n int) RETURNS text LANGUAGE plpgsql AS $$
    DECLARE c refcursor := 'c'; x int; y int; s bigint := 0;
    BEGIN
      FOR i IN 1..n LOOP
        FETCH c INTO x, y;
        EXIT WHEN NOT found;
        s := s + y;
      END LOOP;
      RETURN format('%s %s sum %s', x, y, s);
    END $$;
  CREATE FUNCTION cla_for(bad int, w int) RETURNS text LANGUAGE plpgsql AS $$
    DECLARE q int; n int := 0;
    BEGIN
      FOR q IN SELECT 100 / (id - bad) + v FROM cla_t LOOP
        n := n + 1;
        IF n = w THEN PERFORM pg_advisory_xact_lock(7351); END IF;
      END LOOP;
      RETURN 'all ' || n;
    EXCEPTION WHEN division_by_zero THEN RETURN 'failed after ' || n;
    END $$;
}

teardown
{
  DROP FUNCTION cla_open(), cla_walk(), cla_next(int), cla_for(int, int);
  DROP TABLE cla_t;
}

session s1
step s1b	{ BEGIN; }
step s1s	{ BEGIN ISOLATION LEVEL SERIALIZABLE; SET LOCAL enable_seqscan = off; }
step s1o	{ SELECT cla_open(); }
step s1w	{ SELECT cla_walk(); }
step s1n	{ SELECT cla_next(12); }
step s1a	{ SELECT cla_next(200); }
step s1p	{ FETCH BACKWARD 3 FROM c; }
step s1m	{ MOVE ABSOLUTE 11 FROM c; }
step s1u	{ UPDATE cla_t SET v = v + 1000 WHERE CURRENT OF c RETURNING *; }
step s1i	{ INSERT INTO cla_t VALUES (300, 300); }
step s1t	{ SELECT * FROM cla_t WHERE v > 100 OR id > 100 ORDER BY id; }
step s1f	{ SELECT cla_for(40, 7); }
step s1g	{ SELECT cla_for(200, 7); }
step s1c	{ COMMIT; }

session s2
step s2b	{ BEGIN; }
step s2l	{ SELECT pg_advisory_xact_lock(7351); }
step s2s	{ BEGIN ISOLATION LEVEL SERIALIZABLE; SET LOCAL enable_seqscan = off; }
step s2u	{ UPDATE cla_t SET v = v + 100 WHERE id IN (5, 12, 13, 20); DELETE FROM cla_t WHERE id IN (14, 24); INSERT INTO cla_t VALUES (200, 200); }
step s2r	{ SELECT count(*) FROM cla_t WHERE id = 300; }
step s2f	{ UPDATE cla_t SET v = v + 100 WHERE id = 90; }
step s2n	{ UPDATE cla_t SET v = v + 100 WHERE id = 3; }
step s2c	{ COMMIT; }
step s2v	{ VACUUM cla_t; }

permutation s1b s1o s1n s2u s2v s1n s1p s1a s1p s1c
permutation s1b s1w s1n s2u s2v s1n s1p s1a s1p s1c
permutation s1b s1o s1n s1n s1u s1p s1u s1m s1n s1t s1c
permutation s1b s1o s1n s2b s2u s1n s1u s2c s1t s1c
permutation s1s s1w s1n s1n s2s s2r s2f s1i s1c s2c
permutation s1s s1w s1n s1n s2s s2r s2n s1i s1c s2c
permutation s2b s2l s1f s2u s2c
permutation s2b s2l s1g s2u s2c s1g
