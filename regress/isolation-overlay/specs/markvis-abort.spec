# Pages that hold rows of an aborted insert or an aborted subtransaction: a read never lets an index-only scan take them
# from the index.

setup
{
  CREATE TABLE markabort (id int PRIMARY KEY, v int, pad text) WITH (autovacuum_enabled = off);
  INSERT INTO markabort SELECT g, 0, repeat('x', 200) FROM generate_series(1, 200, 2) g;
}

teardown
{
  DROP TABLE markabort;
}

session writer
step wb		{ BEGIN; }
step wi		{ INSERT INTO markabort SELECT g, 0, repeat('x', 200) FROM generate_series(2, 100, 2) g; }
step wsub	{ SAVEPOINT s; INSERT INTO markabort SELECT g, 0, repeat('x', 200) FROM generate_series(102, 200, 2) g; }
step wback	{ ROLLBACK TO s; }
step wi2	{ INSERT INTO markabort SELECT g, 0, repeat('x', 200) FROM generate_series(301, 340) g; }
step wc		{ COMMIT; }
step wa		{ ROLLBACK; }

session reader
step rs		{ SELECT count(pad), max(id) FROM markabort; }

session ios
setup		{ SET enable_seqscan = off; SET enable_bitmapscan = off; }
step ri		{ SELECT count(id), max(id) FROM markabort WHERE id > 0; }

permutation wb wi rs ri wa ri rs ri
permutation wb wi wsub wback rs ri wc ri rs ri
permutation wb wi wsub wback wi2 rs ri wc ri rs ri
permutation wb wi wsub rs wback rs ri wa ri rs ri
permutation wb wi wa wi rs ri rs ri
