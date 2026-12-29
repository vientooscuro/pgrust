# An EXCEPT whose left side is empty for the first outer rows skips its right side there; the hashed subquery only that
# side reads is built at a later outer row. Expected output from PostgreSQL 19.

setup
{
  CREATE TABLE mls_o(id int); CREATE TABLE mls_i(id int, g int);
  INSERT INTO mls_o SELECT generate_series(1, 5);
  INSERT INTO mls_i SELECT i, i % 8 FROM generate_series(1, 40) i;
  ANALYZE mls_o; ANALYZE mls_i;
}

teardown
{
  DROP TABLE mls_o, mls_i;
}

session s
step lazy	{ SELECT o.id, (SELECT count(*) FROM (SELECT g FROM mls_i WHERE o.id > 2 EXCEPT SELECT b.g FROM mls_i b WHERE b.g + o.id - o.id IN (SELECT c.id FROM mls_i c WHERE c.id < 4) OR b.g = o.id) z) FROM mls_o o ORDER BY 1; }

permutation lazy
