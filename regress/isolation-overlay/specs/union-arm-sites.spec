# Two partitioned tables under one nested loop, the inner side a join whose partitions' filter holds a subquery: every
# partition's scan reads its own table. Expected output from PostgreSQL 19.

setup
{
  CREATE TABLE uas_a(id int, g int) PARTITION BY RANGE (g);
  CREATE TABLE uas_a0 PARTITION OF uas_a FOR VALUES FROM (0) TO (3); CREATE TABLE uas_a1 PARTITION OF uas_a DEFAULT;
  CREATE TABLE uas_b(id int, g int, t text) PARTITION BY LIST (g);
  CREATE TABLE uas_b0 PARTITION OF uas_b FOR VALUES IN (0, 1); CREATE TABLE uas_b1 PARTITION OF uas_b DEFAULT;
  CREATE TABLE uas_c(id int);
  INSERT INTO uas_a SELECT i, i % 6 FROM generate_series(1, 30) i;
  INSERT INTO uas_b SELECT i, i % 4, repeat('x', i % 5) FROM generate_series(1, 20) i;
  INSERT INTO uas_c SELECT generate_series(1, 5);
  ANALYZE uas_a; ANALYZE uas_b; ANALYZE uas_c;
}

teardown
{
  DROP TABLE uas_a, uas_b, uas_c;
}

session s
step agg	{ SELECT count(*), sum(a.id), sum(x.id) FROM uas_a a, (SELECT z.c, b.id FROM (SELECT 1 c, min('x')) z, uas_b b WHERE z.c <= b.g AND (SELECT length(b.t) LIMIT 1) > 1) x; }
step arms	{ SELECT count(*), sum(a.id), sum(x.id) FROM (SELECT id FROM uas_a0 UNION ALL SELECT id FROM uas_c UNION ALL SELECT id FROM uas_b1) a, (SELECT z.c, b.id FROM (SELECT 1 c, min('x')) z, uas_b b WHERE z.c <= b.g AND (SELECT length(b.t) FROM uas_c LIMIT 1) > 1) x; }

permutation agg arms
