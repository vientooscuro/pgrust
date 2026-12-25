# A sort whose comparator raises, or is cancelled, calls it no more: PostgreSQL's
# error leaves the sort at once, so a slow comparator does not hold up a cancel or
# a statement_timeout. The comparator is a composite type's default btree class in
# PL/pgSQL. Its hundredth call ends in an error (bad) or cancels its own backend
# (cancel) or waits past statement_timeout (timeout); any call after that one is counted: check gives whether the hundredth
# call came, and the calls after it. incr sorts each group of an incremental sort
# by it, where a raise, or a comparator that answers without order (wild: its rows
# may come in any order, but all come), could abort the server. recur's cancel
# comes out of the hash function of a recursive UNION's key. caught sorts again
# after a PL/pgSQL block caught a sort's raise, and nested sorts by a comparator
# that catches one of a sort of its own: both come out in order.

setup
{
  CREATE TYPE crs_v AS (v int);
  CREATE SEQUENCE crs_n;
  CREATE SEQUENCE crs_hit;
  CREATE SEQUENCE crs_late;
  CREATE FUNCTION crs_cmp(a crs_v, b crs_v) RETURNS int LANGUAGE plpgsql AS $$
    BEGIN
      IF current_setting('crs.act') = 'wild' THEN
        RETURN (a.v * 7 + b.v * 13) % 3 - 1;
      ELSIF current_setting('crs.act') = 'nested' THEN
        CASE nextval('public.crs_n')
          WHEN 100 THEN
            BEGIN
              PERFORM id FROM public.crs_t ORDER BY crs_t.a;
              RAISE NOTICE 'not raised';
            EXCEPTION WHEN raise_exception THEN
              RAISE NOTICE 'caught: %', SQLERRM;
            END;
          WHEN 150 THEN RAISE EXCEPTION 'bad pair';
          ELSE NULL;
        END CASE;
        RETURN sign(a.v - b.v)::int;
      END IF;
      IF (SELECT is_called FROM public.crs_hit) THEN
        PERFORM nextval('public.crs_late');
      ELSIF nextval('public.crs_n') = 100 THEN
        PERFORM nextval('public.crs_hit');
        IF current_setting('crs.act') = 'cancel' THEN
          PERFORM pg_cancel_backend(pg_backend_pid());
          PERFORM pg_sleep(10);
        ELSIF current_setting('crs.act') = 'timeout' THEN
          PERFORM pg_sleep(60);
        END IF;
        RAISE EXCEPTION 'bad pair';
      END IF;
      RETURN sign(a.v - b.v)::int;
    END $$;
  CREATE FUNCTION crs_lt(a crs_v, b crs_v) RETURNS bool LANGUAGE sql AS 'SELECT public.crs_cmp(a, b) < 0';
  CREATE OPERATOR < (LEFTARG = crs_v, RIGHTARG = crs_v, FUNCTION = crs_lt, COMMUTATOR = >);
  CREATE FUNCTION crs_le(a crs_v, b crs_v) RETURNS bool LANGUAGE sql AS 'SELECT public.crs_cmp(a, b) <= 0';
  CREATE OPERATOR <= (LEFTARG = crs_v, RIGHTARG = crs_v, FUNCTION = crs_le, COMMUTATOR = >=);
  CREATE FUNCTION crs_eq(a crs_v, b crs_v) RETURNS bool LANGUAGE sql AS 'SELECT public.crs_cmp(a, b) = 0';
  CREATE OPERATOR = (LEFTARG = crs_v, RIGHTARG = crs_v, FUNCTION = crs_eq, COMMUTATOR = =, HASHES, MERGES);
  CREATE FUNCTION crs_ge(a crs_v, b crs_v) RETURNS bool LANGUAGE sql AS 'SELECT public.crs_cmp(a, b) >= 0';
  CREATE OPERATOR >= (LEFTARG = crs_v, RIGHTARG = crs_v, FUNCTION = crs_ge, COMMUTATOR = <=);
  CREATE FUNCTION crs_gt(a crs_v, b crs_v) RETURNS bool LANGUAGE sql AS 'SELECT public.crs_cmp(a, b) > 0';
  CREATE OPERATOR > (LEFTARG = crs_v, RIGHTARG = crs_v, FUNCTION = crs_gt, COMMUTATOR = <);
  CREATE OPERATOR CLASS crs_ops DEFAULT FOR TYPE crs_v USING btree AS
    OPERATOR 1 <, OPERATOR 2 <=, OPERATOR 3 =, OPERATOR 4 >=, OPERATOR 5 >, FUNCTION 1 crs_cmp(crs_v, crs_v);
  CREATE FUNCTION crs_hash(a crs_v) RETURNS int LANGUAGE plpgsql AS $$
    BEGIN PERFORM public.crs_cmp(a, a); RETURN hashint4(a.v); END $$;
  CREATE OPERATOR CLASS crs_hops DEFAULT FOR TYPE crs_v USING hash AS OPERATOR 1 =, FUNCTION 1 crs_hash(crs_v);
  CREATE TABLE crs_t WITH (autovacuum_enabled = off) AS
    SELECT ROW((g * 7919) % 100)::crs_v AS a, g AS id FROM generate_series(1, 200) g;
  ANALYZE crs_t (id);
  CREATE TABLE crs_i WITH (autovacuum_enabled = off) AS
    SELECT ROW((g * 7919) % 1000)::crs_v AS a, g AS id, g % 2 AS p FROM generate_series(1, 400) g;
  CREATE INDEX ON crs_i (p);
  ANALYZE crs_i (id, p);
  CREATE FUNCTION crs_ordered() RETURNS bool LANGUAGE sql AS
    'SELECT array_agg((a).v) = (SELECT array_agg((a).v ORDER BY (a).v) FROM crs_t) FROM (SELECT a FROM crs_t ORDER BY a OFFSET 0) q';
  CREATE FUNCTION crs_caught() RETURNS text LANGUAGE plpgsql AS $$
    BEGIN
      BEGIN
        PERFORM id FROM crs_t ORDER BY a;
        RETURN 'not raised';
      EXCEPTION WHEN raise_exception THEN
        PERFORM setval('crs_hit', 1, false);
      END;
      RETURN 'caught, then in order: ' || crs_ordered();
    END $$;
}

teardown
{
  DROP TABLE crs_t, crs_i;
  DROP FUNCTION crs_ordered, crs_caught;
  DROP TYPE crs_v CASCADE;
  DROP SEQUENCE crs_n, crs_hit, crs_late;
}

session s1
step bad    { SET crs.act = 'raise'; }
step wild   { SET crs.act = 'wild'; SET enable_seqscan = off; }
step byp    { SET enable_seqscan = off; }
step timeout { SET crs.act = 'timeout'; SET statement_timeout = '2s'; }
step nested { SET crs.act = 'nested'; }
step cancel { SET crs.act = 'cancel'; }
step from0  { SELECT setval('crs_n', 1, false) + setval('crs_hit', 1, false) + setval('crs_late', 1, false) AS reset; }
step check  { SELECT h.is_called AS raised, CASE WHEN l.is_called THEN l.last_value ELSE 0 END AS calls_after FROM crs_hit h, crs_late l; }
step sort   { SELECT id FROM crs_t ORDER BY a, id; }
step desc   { SELECT id FROM crs_t ORDER BY a DESC; }
step second { SELECT id FROM crs_t ORDER BY id % 3, a; }
step top    { SELECT id FROM crs_t ORDER BY a LIMIT 5; }
step ties   { SELECT id FROM crs_t ORDER BY a FETCH FIRST 5 ROWS WITH TIES; }
step window { SELECT id, rank() OVER (ORDER BY a) FROM crs_t; }
step part   { SELECT id, count(*) OVER (PARTITION BY a) FROM crs_t; }
step agg    { SELECT string_agg(id::text, ',' ORDER BY a) FROM crs_t; }
step aggby  { SELECT id % 3, string_agg(id::text, ',' ORDER BY a) FROM crs_t GROUP BY 1; }
step count  { SELECT count(DISTINCT a) FROM crs_t; }
step on     { SELECT DISTINCT ON (a) a, id FROM crs_t ORDER BY a, id; }
step group  { SELECT a, count(*) FROM crs_t GROUP BY a; }
step merge  { SELECT x.id FROM crs_t x JOIN crs_t y ON x.a = y.a; }
step arms   { (SELECT a FROM crs_t ORDER BY a) UNION ALL (SELECT a FROM crs_t ORDER BY a DESC); }
step incr   { SELECT id FROM crs_i ORDER BY p, a; }
step plan   { EXPLAIN (COSTS OFF) SELECT id FROM crs_i ORDER BY p, a; }
step all    { SELECT count(*), sum(id) FROM (SELECT id FROM crs_i ORDER BY p, a OFFSET 0) q; }
step recur  { WITH RECURSIVE r(a) AS (SELECT a FROM crs_t UNION SELECT a FROM r) SELECT count(*) FROM r; }
step caught { SELECT crs_caught(); }
step order  { SELECT crs_ordered(); }
step index  { CREATE INDEX ON crs_t (a); }

permutation bad from0 sort check
permutation bad from0 desc check
permutation bad from0 second check
permutation bad from0 top check
permutation bad from0 ties check
permutation bad from0 window check
permutation bad from0 part check
permutation bad from0 agg check
permutation bad from0 aggby check
permutation bad from0 count check
permutation bad from0 on check
permutation bad from0 group check
permutation bad from0 merge check
permutation bad from0 arms check
permutation bad from0 index check
permutation cancel from0 sort check
permutation cancel from0 desc check
permutation cancel from0 second check
permutation cancel from0 top check
permutation cancel from0 ties check
permutation cancel from0 window check
permutation cancel from0 part check
permutation cancel from0 agg check
permutation cancel from0 aggby check
permutation cancel from0 count check
permutation cancel from0 on check
permutation cancel from0 group check
permutation cancel from0 merge check
permutation cancel from0 arms check
permutation cancel from0 index check
permutation bad byp from0 plan incr check
permutation cancel byp from0 incr check
permutation bad from0 recur check
permutation cancel from0 recur check
permutation timeout from0 sort check
permutation timeout byp from0 incr check
permutation timeout from0 merge check
permutation timeout from0 recur check
permutation bad from0 caught
permutation nested from0 order
permutation wild all
