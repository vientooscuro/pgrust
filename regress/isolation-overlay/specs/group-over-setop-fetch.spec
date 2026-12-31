# A sorted group over a set operation read a few rows at a time: a fetch that ended at a group lost the row that had closed
# it, so every fetch took a row out of the next group and a group of one row vanished. Expected output from PostgreSQL 19.
setup
{
  CREATE TABLE gsf_a (v int, w int); INSERT INTO gsf_a SELECT i % 7, i FROM generate_series(0, 40) i;
  CREATE TABLE gsf_b (v int, w int); INSERT INTO gsf_b SELECT i % 9, i FROM generate_series(0, 90) i;
  ANALYZE gsf_a; ANALYZE gsf_b;
}
teardown { DROP TABLE gsf_a, gsf_b; }

session s
step sorted { SET enable_hashagg = off; BEGIN; }
step intersect { DECLARE c_intersect CURSOR FOR SELECT v, count(*), sum(w) FROM (SELECT v, w % 11 w FROM gsf_b INTERSECT SELECT v, w % 5 FROM gsf_a) q GROUP BY v; FETCH 1 FROM c_intersect; FETCH 1 FROM c_intersect; FETCH 2 FROM c_intersect; FETCH ALL FROM c_intersect; CLOSE c_intersect; }
step except { DECLARE c_except CURSOR FOR SELECT v, count(*), sum(w) FROM (SELECT v, w % 11 w FROM gsf_b EXCEPT SELECT v, w % 5 FROM gsf_a) q GROUP BY v; FETCH 1 FROM c_except; FETCH 1 FROM c_except; FETCH 2 FROM c_except; FETCH ALL FROM c_except; CLOSE c_except; }
step intersectall { DECLARE c_intersectall CURSOR FOR SELECT v, count(*), sum(w) FROM (SELECT v, w % 11 w FROM gsf_b INTERSECT ALL SELECT v, w % 5 FROM gsf_a) q GROUP BY v; FETCH 1 FROM c_intersectall; FETCH 1 FROM c_intersectall; FETCH 2 FROM c_intersectall; FETCH ALL FROM c_intersectall; CLOSE c_intersectall; }
step exceptall { DECLARE c_exceptall CURSOR FOR SELECT v, count(*), sum(w) FROM (SELECT v, w % 11 w FROM gsf_b EXCEPT ALL SELECT v, w % 5 FROM gsf_a) q GROUP BY v; FETCH 1 FROM c_exceptall; FETCH 1 FROM c_exceptall; FETCH 2 FROM c_exceptall; FETCH ALL FROM c_exceptall; CLOSE c_exceptall; }
step union { DECLARE c_union CURSOR FOR SELECT v, count(*), sum(w) FROM (SELECT v, w % 11 w FROM gsf_b UNION SELECT v, w % 5 FROM gsf_a) q GROUP BY v; FETCH 1 FROM c_union; FETCH 1 FROM c_union; FETCH 2 FROM c_union; FETCH ALL FROM c_union; CLOSE c_union; }
step having { DECLARE c_having CURSOR FOR SELECT v, count(*) FROM (SELECT v, w FROM gsf_b INTERSECT SELECT v, w FROM gsf_a) q GROUP BY v HAVING count(*) > 0; FETCH 1 FROM c_having; FETCH 1 FROM c_having; FETCH 2 FROM c_having; FETCH ALL FROM c_having; CLOSE c_having; }
step joined { DECLARE c_joined CURSOR FOR SELECT q.v, count(*) FROM (SELECT v, w % 11 w FROM gsf_b EXCEPT SELECT v, w % 5 FROM gsf_a) q JOIN gsf_a a ON a.v = q.v GROUP BY q.v; FETCH 1 FROM c_joined; FETCH 1 FROM c_joined; FETCH 2 FROM c_joined; FETCH ALL FROM c_joined; CLOSE c_joined; }
step filtered { DECLARE c_filtered CURSOR FOR SELECT q.v, string_agg(q.w::text, ',' ORDER BY q.w) FROM (SELECT v, w FROM gsf_b WHERE w < 40 INTERSECT SELECT v, w FROM gsf_b) q WHERE q.w > 3 GROUP BY q.v; FETCH 1 FROM c_filtered; FETCH 1 FROM c_filtered; FETCH 2 FROM c_filtered; FETCH ALL FROM c_filtered; CLOSE c_filtered; }
step done { COMMIT; }

permutation sorted intersect except intersectall exceptall union having joined filtered done
