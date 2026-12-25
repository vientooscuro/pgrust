# Reads that may mark pages all visible, against a transaction that has inserted, updated, deleted or locked rows of them
# and is still open, then ended either way: each index-only scan counts what its snapshot sees.

setup
{
  CREATE TABLE markdml (id int PRIMARY KEY, v int, pad text) WITH (autovacuum_enabled = off);
  INSERT INTO markdml SELECT g, 0, repeat('x', 200) FROM generate_series(1, 200) g;
}

teardown
{
  DROP TABLE markdml;
}

session writer
setup		{ BEGIN; }
step wi		{ INSERT INTO markdml SELECT g, 0, repeat('x', 200) FROM generate_series(201, 400) g; }
step wu		{ UPDATE markdml SET v = 1 WHERE id % 10 = 0; }
step wk		{ UPDATE markdml SET id = id + 1000 WHERE id % 10 = 0; }
step wd		{ DELETE FROM markdml WHERE id % 10 = 0; }
step wl		{ SELECT count(*) FROM (SELECT id FROM markdml WHERE id % 10 = 0 FOR SHARE) s; }
step wc		{ COMMIT; }
step wa		{ ROLLBACK; }

session reader
step rs		{ SELECT count(pad), sum(v) FROM markdml; }

session ios
setup		{ SET enable_seqscan = off; SET enable_bitmapscan = off; }
step ri		{ SELECT count(id), max(id) FROM markdml WHERE id > 0; }

permutation wi rs ri wc ri rs ri
permutation wi rs ri wa ri rs ri
permutation wu rs ri wc ri rs ri
permutation wu rs ri wa ri rs ri
permutation wk rs ri wc ri rs ri
permutation wk rs ri wa ri rs ri
permutation wd rs ri wc ri rs ri
permutation wd rs ri wa ri rs ri
permutation wl rs ri wc ri rs ri
# marked first, changed after
permutation rs ri wd ri wc ri rs ri
permutation rs ri wk ri wa ri rs ri
permutation rs ri wl wd ri wc ri rs ri
