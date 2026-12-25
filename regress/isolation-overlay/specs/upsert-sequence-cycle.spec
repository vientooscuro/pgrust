# ON CONFLICT DO NOTHING keeps the first row of a key. A nextval that may cycle
# repeats its keys, so the rows a hash join returns unmatched must come in its
# table's order, whatever sequence the statement ran with before.

setup
{
  CREATE TABLE usc_t (id bigint UNIQUE, v int);
  CREATE TABLE usc_f AS SELECT g + 100000 AS k FROM generate_series(1, 20000) g;
  CREATE TABLE usc_d AS SELECT g AS k, g AS v FROM generate_series(1, 50) g;
  CREATE SEQUENCE usc_inc;
  CREATE SEQUENCE usc_cyc MAXVALUE 2 CYCLE;
}
setup { VACUUM ANALYZE usc_f; }
setup { VACUUM ANALYZE usc_d; }

teardown { DROP TABLE usc_t, usc_f, usc_d; DROP SEQUENCE usc_inc, usc_cyc; }

session s1
setup { SET enable_mergejoin = off; SET enable_nestloop = off; }
step inc    { INSERT INTO usc_t SELECT nextval('usc_inc'), d.v FROM usc_f f RIGHT JOIN usc_d d ON f.k = d.k ON CONFLICT DO NOTHING; }
step cyc    { INSERT INTO usc_t SELECT nextval('usc_cyc'), d.v FROM usc_f f RIGHT JOIN usc_d d ON f.k = d.k ON CONFLICT DO NOTHING; }
step prep   { PREPARE usc_p AS INSERT INTO usc_t SELECT nextval('usc_inc'), d.v FROM usc_f f RIGHT JOIN usc_d d ON f.k = d.k ON CONFLICT DO NOTHING; }
step exec   { EXECUTE usc_p; }
step rows   { SELECT count(*), min(v) FILTER (WHERE id = 1) AS first, min(v) FILTER (WHERE id = 2) AS second FROM usc_t; }
step count  { SELECT count(*), count(DISTINCT v) FROM usc_t; }
step clear  { TRUNCATE usc_t; }
step dealloc { DEALLOCATE usc_p; }

session s2
step cycle   { ALTER SEQUENCE usc_inc MAXVALUE 2 CYCLE RESTART 1; }
step nocycle { ALTER SEQUENCE usc_inc NO MAXVALUE NO CYCLE RESTART 1; }

permutation inc count clear cyc rows
permutation cyc rows clear inc count
permutation inc count clear cycle inc rows clear nocycle inc count
permutation prep exec exec count clear cycle exec rows clear nocycle exec count clear cycle exec rows dealloc
