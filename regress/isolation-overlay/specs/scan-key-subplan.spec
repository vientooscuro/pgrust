# An index key computed by a SubPlan. The expected output is what
# PostgreSQL 19 printed.

setup
{
  CREATE TABLE sks_t(id int PRIMARY KEY); INSERT INTO sks_t SELECT generate_series(1, 2000); ANALYZE sks_t;
}

teardown
{
  DROP TABLE sks_t;
}

session s
step null	{ SELECT * FROM sks_t WHERE id = (NULL::int IN (SELECT id FROM sks_t))::int; }
step found	{ SELECT * FROM sks_t WHERE id = (3 IN (SELECT id FROM sks_t))::int; }
step not_in	{ SELECT * FROM sks_t WHERE id = (3 NOT IN (SELECT id FROM sks_t WHERE id > 5000))::int; }
step range	{ SELECT * FROM sks_t WHERE id BETWEEN (1 IN (SELECT id FROM sks_t))::int AND 1 + (2 IN (SELECT id FROM sks_t))::int ORDER BY 1; }
step inner	{ SELECT * FROM sks_t a WHERE id = (SELECT max(id) FROM sks_t b WHERE b.id = (3 IN (SELECT id FROM sks_t))::int); }

permutation null found not_in range inner
