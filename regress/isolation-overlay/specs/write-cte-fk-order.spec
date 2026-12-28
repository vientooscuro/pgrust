# Two writes of tables with foreign keys, one reading the other's RETURNING rows: the checks run in the order PostgreSQL
# queues them, so the first violation names the same constraint. Refused (0A000) where PostgreSQL may never pull the CTE, or where a
# CTE nothing reads has an InitPlan of its own beside the statement's own write.

setup
{
  CREATE TABLE fc (id int PRIMARY KEY);
  INSERT INTO fc VALUES (1);
  CREATE TABLE fo (id int PRIMARY KEY, cust int CONSTRAINT fo_cust REFERENCES fc);
  CREATE TABLE fi (oid int CONSTRAINT fi_order REFERENCES fo, cust int CONSTRAINT fi_cust REFERENCES fc);
  CREATE TABLE fl (oid int CONSTRAINT fl_order REFERENCES fo);
  INSERT INTO fo VALUES (10, 1);
}

teardown { DROP TABLE fl, fi, fo, fc; }

session s1
step ok { WITH o AS (INSERT INTO fo VALUES (1, 1) RETURNING id), i AS (INSERT INTO fi SELECT o.id, 1 FROM o, (VALUES (1), (2)) v(n) RETURNING oid) SELECT o.id, count(*) FROM o, i GROUP BY 1; }
step both { WITH o AS (INSERT INTO fo VALUES (1, 7) RETURNING id), i AS (INSERT INTO fi SELECT o.id, 8 FROM o) SELECT id FROM o; }
step child { WITH o AS (INSERT INTO fo VALUES (1, 1) RETURNING id) INSERT INTO fi SELECT o.id, 8 FROM o; }
step inq { WITH i AS (INSERT INTO fi SELECT 10, g FROM generate_series(1, 3) g RETURNING oid) UPDATE fo SET cust = 9 WHERE id IN (SELECT oid FROM i); }
step inq1 { WITH i AS (INSERT INTO fi SELECT 10, 1 FROM generate_series(1, 3) g RETURNING oid), u AS (UPDATE fo SET cust = 1 WHERE id IN (SELECT oid FROM i)) SELECT 1; }
step two { WITH a AS (INSERT INTO fo VALUES (2, 7)), b AS (INSERT INTO fi VALUES (10, 8)) SELECT 1; }
step twook { WITH a AS (INSERT INTO fo VALUES (2, 1)), b AS (INSERT INTO fi VALUES (10, 1)) SELECT 1; }
step three { WITH o AS (INSERT INTO fc VALUES (5) RETURNING id), a AS (INSERT INTO fo SELECT 3, o.id + 1 FROM o), b AS (INSERT INTO fi SELECT 10, o.id + 2 FROM o) SELECT id FROM o; }
step threeok { WITH o AS (INSERT INTO fo VALUES (4, 1) RETURNING id), a AS (INSERT INTO fi SELECT o.id, 1 FROM o), b AS (INSERT INTO fl SELECT o.id FROM o) SELECT id FROM o; }
step count { WITH o AS (INSERT INTO fo VALUES (5, 7) RETURNING id) INSERT INTO fi SELECT 10, 8 + count(o.id) FROM (SELECT id FROM fo WHERE id < 0) s LEFT JOIN o ON o.id = s.id; }
step empty { WITH o AS (INSERT INTO fo VALUES (5, 7) RETURNING id) INSERT INTO fi SELECT 10, 8 FROM (SELECT id FROM fo WHERE id < 0) s JOIN o ON o.id = s.id; }
step init { WITH o AS (INSERT INTO fo SELECT 6, 6 + count(*) FROM fc), p AS (DELETE FROM fl WHERE oid < (SELECT count(*) FROM fc)) INSERT INTO fi VALUES (10, 8); }
step initdel { WITH o AS (UPDATE fo SET cust = 7 WHERE id > (SELECT count(*) FROM fc)) UPDATE fi SET cust = 8; }
step fill { INSERT INTO fi VALUES (10, 1); }
step merge { SET enable_hashjoin = off; SET enable_nestloop = off; }
step anti { WITH o AS (INSERT INTO fo VALUES (5, 7) RETURNING id) INSERT INTO fi SELECT 10, 8 + count(*) FROM (SELECT id FROM fo WHERE id < 0) s WHERE NOT EXISTS (SELECT 1 FROM o WHERE o.id = s.id); }
step rows { SELECT (SELECT count(*) FROM fo), (SELECT count(*) FROM fi); }

permutation ok rows
permutation both rows
permutation child rows
permutation inq rows
permutation inq1 rows
permutation two rows
permutation twook rows
permutation three rows
permutation threeok rows
permutation count rows
permutation empty rows
permutation anti rows
permutation merge anti rows
permutation init rows
permutation fill initdel rows
