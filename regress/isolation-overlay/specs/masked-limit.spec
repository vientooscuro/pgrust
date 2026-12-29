# The side of an EXCEPT, INTERSECT or hash join that PostgreSQL never starts, the other one being empty, has a negative
# LIMIT or OFFSET: no error. Expected output from PostgreSQL 19.

setup
{
  CREATE TABLE mkl_s(id int, g int); INSERT INTO mkl_s SELECT i, i % 7 FROM generate_series(1, 40) i; ANALYZE mkl_s;
}

teardown
{
  DROP TABLE mkl_s;
}

session s
setup		{ SET enable_hashagg = off; SET plan_cache_mode = force_generic_plan; }
step off	{ SELECT id FROM mkl_s WHERE id > 99 EXCEPT (SELECT id FROM mkl_s OFFSET -1); }
step lim	{ SELECT id FROM mkl_s WHERE id > 99 EXCEPT (SELECT id FROM mkl_s LIMIT -1); }
step prep	{ PREPARE q(int) AS SELECT id FROM mkl_s WHERE id > 99 EXCEPT (SELECT id FROM mkl_s ORDER BY g OFFSET $1); EXECUTE q(-1); }
step join	{ SELECT count(*) FROM (SELECT * FROM mkl_s WHERE id > 99) a JOIN (SELECT id FROM mkl_s ORDER BY g OFFSET -1) b ON a.id = b.id; }
step deep	{ SELECT count(*) FROM (SELECT * FROM mkl_s WHERE id > 99) a JOIN (SELECT x.id FROM mkl_s x JOIN (SELECT id FROM mkl_s ORDER BY g OFFSET -1) y ON x.id = y.id) b ON a.id = b.id; }
step some	{ SELECT count(*) FROM (SELECT * FROM mkl_s WHERE id > 38) a JOIN (SELECT id FROM mkl_s ORDER BY g OFFSET 3) b ON a.id = b.id; }
step reached	{ SELECT id FROM mkl_s WHERE id > 39 EXCEPT (SELECT id FROM mkl_s OFFSET -1); }

permutation off lim prep join deep some reached
