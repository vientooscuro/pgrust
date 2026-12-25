# A backend terminated inside a sort's comparator ends there: the comparator, a
# composite type's default btree class in PL/pgSQL, is called no more, so a slow
# one does not hold up the exit (comparator-raise has an error and a cancel).
# One permutation: the session is gone after it.

setup
{
  CREATE TYPE crt_v AS (v int);
  CREATE SEQUENCE crt_n;
  CREATE SEQUENCE crt_hit;
  CREATE SEQUENCE crt_late;
  CREATE FUNCTION crt_cmp(a crt_v, b crt_v) RETURNS int LANGUAGE plpgsql AS $$
    BEGIN
      IF (SELECT is_called FROM crt_hit) THEN
        PERFORM nextval('crt_late');
      ELSIF nextval('crt_n') = 100 THEN
        PERFORM nextval('crt_hit');
        PERFORM pg_terminate_backend(pg_backend_pid());
        PERFORM pg_sleep(10);
      END IF;
      RETURN sign(a.v - b.v)::int;
    END $$;
  CREATE FUNCTION crt_lt(a crt_v, b crt_v) RETURNS bool LANGUAGE sql AS 'SELECT crt_cmp(a, b) < 0';
  CREATE OPERATOR < (LEFTARG = crt_v, RIGHTARG = crt_v, FUNCTION = crt_lt, COMMUTATOR = >);
  CREATE FUNCTION crt_le(a crt_v, b crt_v) RETURNS bool LANGUAGE sql AS 'SELECT crt_cmp(a, b) <= 0';
  CREATE OPERATOR <= (LEFTARG = crt_v, RIGHTARG = crt_v, FUNCTION = crt_le, COMMUTATOR = >=);
  CREATE FUNCTION crt_eq(a crt_v, b crt_v) RETURNS bool LANGUAGE sql AS 'SELECT crt_cmp(a, b) = 0';
  CREATE OPERATOR = (LEFTARG = crt_v, RIGHTARG = crt_v, FUNCTION = crt_eq, COMMUTATOR = =);
  CREATE FUNCTION crt_ge(a crt_v, b crt_v) RETURNS bool LANGUAGE sql AS 'SELECT crt_cmp(a, b) >= 0';
  CREATE OPERATOR >= (LEFTARG = crt_v, RIGHTARG = crt_v, FUNCTION = crt_ge, COMMUTATOR = <=);
  CREATE FUNCTION crt_gt(a crt_v, b crt_v) RETURNS bool LANGUAGE sql AS 'SELECT crt_cmp(a, b) > 0';
  CREATE OPERATOR > (LEFTARG = crt_v, RIGHTARG = crt_v, FUNCTION = crt_gt, COMMUTATOR = <);
  CREATE OPERATOR CLASS crt_ops DEFAULT FOR TYPE crt_v USING btree AS
    OPERATOR 1 <, OPERATOR 2 <=, OPERATOR 3 =, OPERATOR 4 >=, OPERATOR 5 >, FUNCTION 1 crt_cmp(crt_v, crt_v);
  CREATE TABLE crt_t WITH (autovacuum_enabled = off) AS
    SELECT ROW((g * 7919) % 100)::crt_v AS a, g AS id FROM generate_series(1, 200) g;
}

teardown
{
  DROP TABLE crt_t;
  DROP TYPE crt_v CASCADE;
  DROP SEQUENCE crt_n, crt_hit, crt_late;
}

session s1
step sort  { SELECT id FROM crt_t ORDER BY a, id; }

session s2
step check { SELECT h.is_called AS terminated, CASE WHEN l.is_called THEN l.last_value ELSE 0 END AS calls_after FROM crt_hit h, crt_late l; }

permutation sort check
