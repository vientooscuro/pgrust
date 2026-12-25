# An INTERSECT or EXCEPT subquery as a nested loop's outer side, its rows handed
# on to an inner that stops part of the way through: a cursor's FETCH, or a row
# lock's recheck of a concurrently updated row. The resumed scan goes on inside
# the same set operation row; it went on to the next one, and that row's first
# inner rows were lost. PostgreSQL returns the hashed forms in another order, so
# the rows are collected and sorted (got).

setup
{
  CREATE TABLE snr_a (id int PRIMARY KEY, t text);
  CREATE TABLE snr_b (k int);
  INSERT INTO snr_a SELECT g, '' FROM generate_series(1, 3) g;
  INSERT INTO snr_b SELECT g % 5 FROM generate_series(1, 15) g;
  CREATE FUNCTION snr_got(q text) RETURNS text LANGUAGE plpgsql AS $$
    DECLARE c refcursor; r record; got text[] := ARRAY[]::text[];
    BEGIN
      OPEN c FOR EXECUTE q;
      LOOP FETCH c INTO r; EXIT WHEN NOT FOUND; got := got || (r::text); END LOOP;
      RETURN (SELECT string_agg(x, ' ' ORDER BY x) FROM unnest(got) x);
    END $$;
}
setup { VACUUM ANALYZE snr_a; }
setup { VACUUM ANALYZE snr_b; }

teardown { DROP FUNCTION snr_got; DROP TABLE snr_a, snr_b; }

session s1
step b1     { BEGIN; }
step touch  { UPDATE snr_a SET t = 'touched' WHERE id = 2; }
step c1     { COMMIT; }

session s2
step b2     { BEGIN; SET LOCAL enable_hashjoin = off; SET LOCAL enable_mergejoin = off; }
step b2s    { BEGIN; SET LOCAL enable_hashjoin = off; SET LOCAL enable_mergejoin = off; SET LOCAL enable_hashagg = off; }
step inter  { SELECT snr_got('SELECT y.k, a.id FROM (SELECT k FROM snr_b INTERSECT SELECT k FROM snr_b) y JOIN snr_a a ON a.id > y.k - 10'); }
step intall { SELECT snr_got('SELECT y.k, a.id FROM (SELECT k FROM snr_b INTERSECT ALL SELECT k FROM snr_b WHERE k < 3) y JOIN snr_a a ON a.id > y.k - 10'); }
step except { SELECT snr_got('SELECT y.k, a.id FROM (SELECT k FROM snr_b EXCEPT SELECT id FROM snr_a) y JOIN snr_a a ON a.id > y.k - 10'); }
step excall { SELECT snr_got('SELECT y.k, a.id FROM (SELECT k FROM snr_b EXCEPT ALL SELECT id FROM snr_a) y LEFT JOIN snr_a a ON a.id > y.k - 10'); }
step srf    { SELECT snr_got('SELECT y.k, g FROM (SELECT k FROM snr_b INTERSECT ALL SELECT k FROM snr_b) y, LATERAL generate_series(1, y.k) g'); }
step nocol  { SELECT snr_got('SELECT a.id FROM (SELECT FROM snr_b INTERSECT ALL SELECT FROM snr_a) y CROSS JOIN snr_a a'); }
step lock   { SELECT snr_got('SELECT y.k, a.id, a.t FROM (SELECT k FROM snr_b INTERSECT SELECT k FROM snr_b) y JOIN snr_a a ON a.id > y.k - 10 FOR UPDATE OF a'); }
step lockeq { SELECT snr_got('SELECT y.k, a.id, a.t FROM (SELECT k FROM snr_b INTERSECT SELECT k FROM snr_b) y JOIN snr_a a ON a.id = y.k FOR UPDATE OF a'); }
step open   { DECLARE c CURSOR FOR SELECT y.k, a.id FROM (SELECT k FROM snr_b INTERSECT SELECT k FROM snr_b) y JOIN snr_a a ON a.id > y.k - 10; }
step two    { FETCH 2 FROM c; }
step rest   { FETCH ALL FROM c; }
step c2     { COMMIT; }

permutation b2 inter intall except excall srf nocol c2
permutation b2s inter intall except excall srf nocol c2
permutation b2s open two two rest c2
permutation b1 touch b2 lock c1 c2
permutation b1 touch b2s lock c1 c2
permutation b1 touch b2 lockeq c1 c2
