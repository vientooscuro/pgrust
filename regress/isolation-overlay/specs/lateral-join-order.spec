# A grouping set over a LATERAL subquery of two tables that reads an outer join's nullable side: PostgreSQL 19's join search
# finds no plan and raises "failed to build any 4-way joins", where its genetic search finds one
# (docs/conformance/join-search.md). The error is the statement's alone, here as there: an EXCEPTION block takes it, twice by
# one cached plan too, the session goes on, and no lock of the planning is left. Expected output from PostgreSQL 19.

setup
{
  CREATE TABLE ljo_a (x int); INSERT INTO ljo_a VALUES (0), (1), (3);
  CREATE TABLE ljo_b (q1 int, q2 int); INSERT INTO ljo_b VALUES (0, 3), (3, 0), (7, 7), (3, null), (null, 1);
  CREATE TABLE ljo_c (x int); INSERT INTO ljo_c VALUES (1), (2);
  CREATE INDEX ON ljo_b (q2);
  CREATE FUNCTION ljo_f() RETURNS text LANGUAGE plpgsql AS $$
  DECLARE r text := '';
  BEGIN
    FOR i IN 1..2 LOOP
      BEGIN
        PERFORM t4.a, count(*) FROM ljo_a t2 LEFT JOIN ljo_b t3 ON t2.x = t3.q2 CROSS JOIN LATERAL (SELECT t3.q1 FROM ljo_c u CROSS JOIN ljo_c w) t4(a) GROUP BY CUBE (t4.a);
        r := r || i || ' planned ';
      EXCEPTION WHEN internal_error THEN r := r || i || ' ' || SQLSTATE || ' ' || SQLERRM || ' ';
      END;
    END LOOP;
    RETURN r || (SELECT count(*) FROM ljo_a);
  END $$;
  ANALYZE ljo_a; ANALYZE ljo_b; ANALYZE ljo_c;
}

teardown
{
  DROP FUNCTION ljo_f(); DROP TABLE ljo_a, ljo_b, ljo_c;
}

session s1
step crossed { SELECT t4.a, count(*) FROM ljo_a t2 LEFT JOIN ljo_b t3 ON t2.x = t3.q2 CROSS JOIN LATERAL (SELECT t3.q1 FROM ljo_c u CROSS JOIN ljo_c w) t4(a) GROUP BY CUBE (t4.a) ORDER BY 1, 2; }
step outer { SELECT t4.a, count(*) FROM ljo_b t3 RIGHT JOIN ljo_a t2 ON t2.x = t3.q2 CROSS JOIN LATERAL (SELECT t3.q1 FROM ljo_c u LEFT JOIN ljo_a w ON u.x = w.x) t4(a) GROUP BY ROLLUP (t4.a) ORDER BY 1, 2; }
step full { SELECT (t4.a IS NULL) AS n, count(*), grouping(t4.a IS NULL) FROM (SELECT coalesce(u.q2, -1), u.q1 + 1 FROM ljo_b u WHERE u.q1 > u.q2) t0(a, b) RIGHT JOIN ljo_b t1 ON true FULL JOIN (SELECT u.x, (u.x IS NULL)::int FROM ljo_a u) t2(a, b) ON t0.a = t2.a LEFT JOIN ljo_b t3 ON t2.b = t3.q2 CROSS JOIN LATERAL (SELECT t3.q1, w.c FROM ljo_c u LEFT JOIN (SELECT x AS p, 1 AS c FROM ljo_a) w ON u.x = w.p) t4(a, b) GROUP BY CUBE ((t4.a IS NULL)) ORDER BY 1, 2, 3; }
step deeper { SELECT t4.a, t5.a AS b, count(*) FROM ljo_a t2 LEFT JOIN ljo_b t3 ON t2.x = t3.q2 CROSS JOIN LATERAL (SELECT t3.q1 FROM ljo_c u CROSS JOIN ljo_c w) t4(a) LEFT JOIN LATERAL (SELECT t3.q2 FROM ljo_a u JOIN ljo_c w ON u.x = w.x) t5(a) ON t5.a = t2.x GROUP BY GROUPING SETS ((t4.a, t5.a), ()) ORDER BY 1, 2, 3; }
step inner { SELECT t4.a, count(*) FROM ljo_a t2 JOIN ljo_b t3 ON t2.x = t3.q2 CROSS JOIN LATERAL (SELECT t3.q1 FROM ljo_c u CROSS JOIN ljo_c w) t4(a) GROUP BY CUBE (t4.a) ORDER BY 1, 2; }
step alive { SELECT count(*) FROM ljo_a; }
step caught { SELECT ljo_f(); }
step begin { BEGIN; }
step saved { SAVEPOINT s; }
step back { ROLLBACK TO s; }
step end { COMMIT; }
step genetic { SET geqo_threshold = 2; }
step normal { RESET geqo_threshold; }

session s2
step locks { SELECT count(*) FROM pg_locks l JOIN pg_class c ON c.oid = l.relation WHERE c.relname LIKE 'ljo_%'; }
step alter { SET lock_timeout = '5s'; ALTER TABLE ljo_b ADD COLUMN z int; DROP INDEX ljo_b_q2_idx; }

permutation crossed alive outer full deeper inner alive genetic crossed outer full deeper inner normal
permutation crossed locks alter caught alive
permutation begin alive saved crossed back alive end alter
