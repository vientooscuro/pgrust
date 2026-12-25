# UPDATE, DELETE and MERGE from a flattened UNION ALL none of whose members is a
# bare table: every one an expression over a table, partitioned or inherited ones
# among them, or a constant row. The target row a member matches is changed by
# another session meanwhile: another column (touch), its key onto another
# member's row (rekey) or onto none (away), a column the statement's WHERE reads
# (fail), or deleted (gone). PostgreSQL's recheck scans the members again and
# joins them with the row's newest version, so the row is written wherever it
# still matches. The hash and merge plans (bh, bm) were refused, and the plan
# made instead could leave the row as the other session had it. In that one, a
# nested loop from the union to the target's index (nl), PostgreSQL itself finds
# the row only when the union's first row is its match: 1 is written, 2 is not.
# shape gives the plan's nodes. The union is also a semi join's inner (semi), an
# aggregate's input (agg), one of two joined sources (beside), and gives a key
# from two members, their rows alike (twice). The semi join has hash plans only:
# its merge plan is refused here and the hash one made instead.

setup
{
  CREATE TABLE uer_t (id int PRIMARY KEY, k int, st text, w text);
  INSERT INTO uer_t SELECT g, g, 'new', '' FROM generate_series(1, 90) g;
  CREATE TABLE uer_a (k int, v int);
  INSERT INTO uer_a SELECT g, 100 + g FROM generate_series(1, 4) g;
  CREATE TABLE uer_b (k int, v int);
  INSERT INTO uer_b SELECT g, 200 + g FROM generate_series(11, 14) g;
  CREATE TABLE uer_p (k int, v int) PARTITION BY RANGE (k);
  CREATE TABLE uer_p1 PARTITION OF uer_p FOR VALUES FROM (0) TO (10);
  CREATE TABLE uer_p2 PARTITION OF uer_p FOR VALUES FROM (10) TO (100);
  INSERT INTO uer_p SELECT * FROM uer_a UNION ALL SELECT * FROM uer_b;
  CREATE TABLE uer_i (k int, v int);
  CREATE TABLE uer_i1 () INHERITS (uer_i);
  INSERT INTO uer_i SELECT * FROM uer_a;
  INSERT INTO uer_i1 SELECT * FROM uer_b;
  CREATE FUNCTION uer_shape(q text) RETURNS text LANGUAGE plpgsql AS $$
    DECLARE l record; s text; p text := '';
    BEGIN
      FOR l IN EXECUTE 'EXPLAIN (COSTS OFF) ' || q LOOP
        s := substring(l."QUERY PLAN" from '^ *(?:->  )?([A-Z][A-Za-z ]*?)(?: on .*| using .*)?$');
        IF s IS NOT NULL THEN p := p || ' / ' || s; END IF;
      END LOOP;
      RETURN substring(p from 4);
    END $$;
}
setup { VACUUM ANALYZE uer_t; }
setup { VACUUM ANALYZE uer_a; }
setup { VACUUM ANALYZE uer_b; }
setup { VACUUM ANALYZE uer_p; }
setup { VACUUM ANALYZE uer_i; }
setup { VACUUM ANALYZE uer_i1; }

teardown { DROP FUNCTION uer_shape; DROP TABLE uer_t, uer_a, uer_b, uer_p, uer_i, uer_i1; }

session s1
step b1       { BEGIN; }
step touch    { UPDATE uer_t SET st = 'new' WHERE id = 2; }
step first    { UPDATE uer_t SET st = 'new' WHERE id = 1; }
step rekey    { UPDATE uer_t SET k = 12 WHERE id = 2; }
step away     { UPDATE uer_t SET k = 80 WHERE id = 2; }
step fail     { UPDATE uer_t SET st = 'old' WHERE id = 2; }
step gone     { DELETE FROM uer_t WHERE id = 2; }
step c1       { COMMIT; }

session s2
step bh       { BEGIN; SET LOCAL enable_mergejoin = off; SET LOCAL enable_nestloop = off; }
step bm       { BEGIN; SET LOCAL enable_hashjoin = off; SET LOCAL enable_nestloop = off; }
step nl       { BEGIN; SET LOCAL enable_hashjoin = off; SET LOCAL enable_mergejoin = off; SET LOCAL enable_seqscan = off; }
step rr       { BEGIN ISOLATION LEVEL REPEATABLE READ; SET LOCAL enable_mergejoin = off; SET LOCAL enable_nestloop = off; }
step upd_expr  { UPDATE uer_t t SET w = y.v::text FROM (SELECT k + 0 AS k, v FROM uer_a WHERE v > 0 UNION ALL SELECT k + 0, v FROM uer_b WHERE v > 0) y WHERE y.k = t.k AND t.st = 'new'; }
step del_expr  { DELETE FROM uer_t t USING (SELECT k + 0 AS k, v FROM uer_a WHERE v > 0 UNION ALL SELECT k + 0, v FROM uer_b WHERE v > 0) y WHERE y.k = t.k AND t.st = 'new'; }
step mrg_expr  { MERGE INTO uer_t t USING (SELECT k + 0 AS k, v FROM uer_a WHERE v > 0 UNION ALL SELECT k + 0, v FROM uer_b WHERE v > 0) y ON y.k = t.k AND t.st = 'new' WHEN MATCHED THEN UPDATE SET w = y.v::text; }
step ret_expr  { UPDATE uer_t t SET w = y.v::text FROM (SELECT k + 0 AS k, v FROM uer_a WHERE v > 0 UNION ALL SELECT k + 0, v FROM uer_b WHERE v > 0) y WHERE y.k = t.k AND t.st = 'new' RETURNING t.id, t.k, t.w; }
step upd_const { UPDATE uer_t t SET w = y.v::text FROM (SELECT 1 AS k, 101 AS v UNION ALL SELECT 2, 102 UNION ALL SELECT 12, 212) y WHERE y.k = t.k AND t.st = 'new'; }
step del_const { DELETE FROM uer_t t USING (SELECT 1 AS k, 101 AS v UNION ALL SELECT 2, 102 UNION ALL SELECT 12, 212) y WHERE y.k = t.k AND t.st = 'new'; }
step mrg_const { MERGE INTO uer_t t USING (SELECT 1 AS k, 101 AS v UNION ALL SELECT 2, 102 UNION ALL SELECT 12, 212) y ON y.k = t.k AND t.st = 'new' WHEN MATCHED THEN UPDATE SET w = y.v::text; }
step upd_mixed { UPDATE uer_t t SET w = y.v::text FROM (SELECT k + 0 AS k, v FROM uer_a WHERE v > 0 UNION ALL SELECT 12, 212) y WHERE y.k = t.k AND t.st = 'new'; }
step mrg_mixed { MERGE INTO uer_t t USING (SELECT k + 0 AS k, v FROM uer_a WHERE v > 0 UNION ALL SELECT 12, 212) y ON y.k = t.k AND t.st = 'new' WHEN MATCHED THEN UPDATE SET w = y.v::text; }
step upd_part  { UPDATE uer_t t SET w = y.v::text FROM (SELECT k + 0 AS k, v FROM uer_p WHERE v > 0 UNION ALL SELECT k + 50, v FROM uer_a WHERE v > 0) y WHERE y.k = t.k AND t.st = 'new'; }
step del_part  { DELETE FROM uer_t t USING (SELECT k + 0 AS k, v FROM uer_p WHERE v > 0 UNION ALL SELECT k + 50, v FROM uer_a WHERE v > 0) y WHERE y.k = t.k AND t.st = 'new'; }
step upd_inh   { UPDATE uer_t t SET w = y.v::text FROM (SELECT k + 0 AS k, v FROM uer_i WHERE v > 0 UNION ALL SELECT k + 50, v FROM uer_a WHERE v > 0) y WHERE y.k = t.k AND t.st = 'new'; }
step mrg_inh   { MERGE INTO uer_t t USING (SELECT k + 0 AS k, v FROM uer_i WHERE v > 0 UNION ALL SELECT k + 50, v FROM uer_a WHERE v > 0) y ON y.k = t.k AND t.st = 'new' WHEN MATCHED THEN UPDATE SET w = y.v::text; }
step pk        { UPDATE uer_t t SET w = y.v::text FROM (SELECT k + 0 AS k, v FROM uer_a WHERE v > 0 UNION ALL SELECT k + 0, v FROM uer_b WHERE v > 0) y WHERE y.k = t.id AND t.st = 'new'; }
step x_expr    { SELECT uer_shape($q$UPDATE uer_t t SET w = y.v::text FROM (SELECT k + 0 AS k, v FROM uer_a WHERE v > 0 UNION ALL SELECT k + 0, v FROM uer_b WHERE v > 0) y WHERE y.k = t.k AND t.st = 'new'$q$); }
step x_const   { SELECT uer_shape($q$UPDATE uer_t t SET w = y.v::text FROM (SELECT 1 AS k, 101 AS v UNION ALL SELECT 2, 102 UNION ALL SELECT 12, 212) y WHERE y.k = t.k AND t.st = 'new'$q$); }
step x_mixed   { SELECT uer_shape($q$UPDATE uer_t t SET w = y.v::text FROM (SELECT k + 0 AS k, v FROM uer_a WHERE v > 0 UNION ALL SELECT 12, 212) y WHERE y.k = t.k AND t.st = 'new'$q$); }
step x_part    { SELECT uer_shape($q$UPDATE uer_t t SET w = y.v::text FROM (SELECT k + 0 AS k, v FROM uer_p WHERE v > 0 UNION ALL SELECT k + 50, v FROM uer_a WHERE v > 0) y WHERE y.k = t.k AND t.st = 'new'$q$); }
step x_inh     { SELECT uer_shape($q$UPDATE uer_t t SET w = y.v::text FROM (SELECT k + 0 AS k, v FROM uer_i WHERE v > 0 UNION ALL SELECT k + 50, v FROM uer_a WHERE v > 0) y WHERE y.k = t.k AND t.st = 'new'$q$); }
step x_pk      { SELECT uer_shape($q$UPDATE uer_t t SET w = y.v::text FROM (SELECT k + 0 AS k, v FROM uer_a WHERE v > 0 UNION ALL SELECT k + 0, v FROM uer_b WHERE v > 0) y WHERE y.k = t.id AND t.st = 'new'$q$); }
step semi      { UPDATE uer_t t SET w = 'semi' WHERE t.k IN (SELECT k + 0 FROM uer_a WHERE v > 0 UNION ALL SELECT k + 0 FROM uer_b WHERE v > 0) AND t.st = 'new'; }
step dsemi     { DELETE FROM uer_t t WHERE t.k IN (SELECT k + 0 FROM uer_a WHERE v > 0 UNION ALL SELECT k + 0 FROM uer_b WHERE v > 0) AND t.st = 'new'; }
step agg       { UPDATE uer_t t SET w = y.v::text FROM (SELECT k, sum(v) AS v FROM (SELECT k + 0 AS k, v FROM uer_a WHERE v > 0 UNION ALL SELECT k + 0, v FROM uer_b WHERE v > 0) u GROUP BY k) y WHERE y.k = t.k AND t.st = 'new'; }
step beside    { UPDATE uer_t t SET w = y.v || ' ' || c.v FROM (SELECT k + 0 AS k, v FROM uer_a WHERE v > 0 UNION ALL SELECT k + 0, v FROM uer_b WHERE v > 0) y JOIN uer_i c ON c.k = y.k WHERE y.k = t.k AND t.st = 'new'; }
step twice     { UPDATE uer_t t SET w = y.v::text FROM (SELECT k + 0 AS k, v FROM uer_i WHERE v > 0 UNION ALL SELECT k + 0, v FROM uer_p WHERE v > 0) y WHERE y.k = t.k AND t.st = 'new'; }
step dtwice    { DELETE FROM uer_t t USING (SELECT k + 0 AS k, v FROM uer_i WHERE v > 0 UNION ALL SELECT k + 0, v FROM uer_p WHERE v > 0) y WHERE y.k = t.k AND t.st = 'new'; }
step x_semi    { SELECT uer_shape($q$UPDATE uer_t t SET w = 'semi' WHERE t.k IN (SELECT k + 0 FROM uer_a WHERE v > 0 UNION ALL SELECT k + 0 FROM uer_b WHERE v > 0) AND t.st = 'new'$q$); }
step x_agg     { SELECT uer_shape($q$UPDATE uer_t t SET w = y.v::text FROM (SELECT k, sum(v) AS v FROM (SELECT k + 0 AS k, v FROM uer_a WHERE v > 0 UNION ALL SELECT k + 0, v FROM uer_b WHERE v > 0) u GROUP BY k) y WHERE y.k = t.k AND t.st = 'new'$q$); }
step x_beside  { SELECT uer_shape($q$UPDATE uer_t t SET w = y.v || ' ' || c.v FROM (SELECT k + 0 AS k, v FROM uer_a WHERE v > 0 UNION ALL SELECT k + 0, v FROM uer_b WHERE v > 0) y JOIN uer_i c ON c.k = y.k WHERE y.k = t.k AND t.st = 'new'$q$); }
step x_twice   { SELECT uer_shape($q$UPDATE uer_t t SET w = y.v::text FROM (SELECT k + 0 AS k, v FROM uer_i WHERE v > 0 UNION ALL SELECT k + 0, v FROM uer_p WHERE v > 0) y WHERE y.k = t.k AND t.st = 'new'$q$); }
step look      { SELECT * FROM uer_t WHERE id < 5 OR id BETWEEN 11 AND 14 ORDER BY id; }
step c2        { COMMIT; }

permutation bh x_expr x_const x_mixed x_part x_inh c2
permutation bm x_expr x_const x_mixed x_part x_inh c2
permutation b1 touch bh upd_expr c1 look c2
permutation b1 rekey bh upd_expr c1 look c2
permutation b1 away bh upd_expr c1 look c2
permutation b1 fail bh upd_expr c1 look c2
permutation b1 gone bh upd_expr c1 look c2
permutation b1 touch bh del_expr c1 look c2
permutation b1 rekey bh del_expr c1 look c2
permutation b1 touch bh mrg_expr c1 look c2
permutation b1 rekey bh mrg_expr c1 look c2
permutation b1 touch bh ret_expr c1 look c2
permutation b1 rekey bh ret_expr c1 look c2
permutation b1 touch bh upd_const c1 look c2
permutation b1 rekey bh upd_const c1 look c2
permutation b1 touch bh del_const c1 look c2
permutation b1 rekey bh del_const c1 look c2
permutation b1 touch bh mrg_const c1 look c2
permutation b1 rekey bh mrg_const c1 look c2
permutation b1 away bh mrg_const c1 look c2
permutation b1 fail bh mrg_const c1 look c2
permutation b1 gone bh mrg_const c1 look c2
permutation b1 touch bh upd_mixed c1 look c2
permutation b1 rekey bh upd_mixed c1 look c2
permutation b1 touch bh mrg_mixed c1 look c2
permutation b1 rekey bh mrg_mixed c1 look c2
permutation b1 touch bh upd_part c1 look c2
permutation b1 rekey bh upd_part c1 look c2
permutation b1 touch bh del_part c1 look c2
permutation b1 rekey bh del_part c1 look c2
permutation b1 away bh del_part c1 look c2
permutation b1 fail bh del_part c1 look c2
permutation b1 gone bh del_part c1 look c2
permutation b1 touch bh upd_inh c1 look c2
permutation b1 rekey bh upd_inh c1 look c2
permutation b1 touch bh mrg_inh c1 look c2
permutation b1 rekey bh mrg_inh c1 look c2
permutation b1 touch bm upd_expr c1 look c2
permutation b1 rekey bm upd_expr c1 look c2
permutation b1 touch bm del_expr c1 look c2
permutation b1 rekey bm del_expr c1 look c2
permutation b1 touch bm mrg_expr c1 look c2
permutation b1 rekey bm mrg_expr c1 look c2
permutation b1 touch bm ret_expr c1 look c2
permutation b1 rekey bm ret_expr c1 look c2
permutation b1 touch bm upd_const c1 look c2
permutation b1 rekey bm upd_const c1 look c2
permutation b1 touch bm del_const c1 look c2
permutation b1 rekey bm del_const c1 look c2
permutation b1 touch bm mrg_const c1 look c2
permutation b1 rekey bm mrg_const c1 look c2
permutation b1 touch bm upd_mixed c1 look c2
permutation b1 rekey bm upd_mixed c1 look c2
permutation b1 touch bm mrg_mixed c1 look c2
permutation b1 rekey bm mrg_mixed c1 look c2
permutation b1 touch bm upd_part c1 look c2
permutation b1 rekey bm upd_part c1 look c2
permutation b1 touch bm del_part c1 look c2
permutation b1 rekey bm del_part c1 look c2
permutation b1 touch bm upd_inh c1 look c2
permutation b1 rekey bm upd_inh c1 look c2
permutation b1 touch bm mrg_inh c1 look c2
permutation b1 rekey bm mrg_inh c1 look c2
permutation bh x_semi x_agg x_beside x_twice c2
permutation bh semi look c2
permutation bh dsemi look c2
permutation bh agg look c2
permutation bh beside look c2
permutation bh twice look c2
permutation bh dtwice look c2
permutation b1 touch bh semi c1 look c2
permutation b1 rekey bh semi c1 look c2
permutation b1 away bh semi c1 look c2
permutation b1 touch bh dsemi c1 look c2
permutation b1 rekey bh dsemi c1 look c2
permutation b1 away bh dsemi c1 look c2
permutation b1 touch bh agg c1 look c2
permutation b1 rekey bh agg c1 look c2
permutation b1 away bh agg c1 look c2
permutation b1 touch bh beside c1 look c2
permutation b1 rekey bh beside c1 look c2
permutation b1 away bh beside c1 look c2
permutation b1 touch bh twice c1 look c2
permutation b1 rekey bh twice c1 look c2
permutation b1 away bh twice c1 look c2
permutation b1 touch bh dtwice c1 look c2
permutation b1 rekey bh dtwice c1 look c2
permutation b1 away bh dtwice c1 look c2
permutation bm x_agg x_beside x_twice c2
permutation b1 touch bm agg c1 look c2
permutation b1 rekey bm agg c1 look c2
permutation b1 away bm agg c1 look c2
permutation b1 touch bm beside c1 look c2
permutation b1 rekey bm beside c1 look c2
permutation b1 away bm beside c1 look c2
permutation b1 touch bm twice c1 look c2
permutation b1 rekey bm twice c1 look c2
permutation b1 away bm twice c1 look c2
permutation b1 touch bm dtwice c1 look c2
permutation b1 rekey bm dtwice c1 look c2
permutation b1 away bm dtwice c1 look c2
permutation nl x_pk c2
permutation b1 first nl pk c1 look c2
permutation b1 touch nl pk c1 look c2
permutation b1 touch rr upd_expr c1 c2
permutation b1 touch rr mrg_const c1 c2
