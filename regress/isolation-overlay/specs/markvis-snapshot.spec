# A read may mark a page of freshly inserted rows all visible, and an index-only scan then answers from the index alone.
# A snapshot older than the insert must keep the page unmarked, whichever read visits it: the old transaction counts the
# rows of its snapshot before, between and after the other sessions' reads.

setup
{
  CREATE TABLE markvis (id int PRIMARY KEY, v int, pad text) WITH (autovacuum_enabled = off);
  INSERT INTO markvis SELECT g, 0, repeat('x', 200) FROM generate_series(1, 200) g;
}

teardown
{
  DROP TABLE markvis;
}

session old
setup		{ SET enable_seqscan = off; SET enable_bitmapscan = off; }
step ob		{ BEGIN ISOLATION LEVEL REPEATABLE READ; }
step oi		{ SELECT count(id), max(id) FROM markvis WHERE id > 0; }
step os		{ SELECT count(pad), sum(v) FROM markvis; }
step oc		{ COMMIT; }

session writer
step wi		{ INSERT INTO markvis SELECT g, 0, repeat('x', 200) FROM generate_series(201, 400) g; }
step wd		{ DELETE FROM markvis WHERE id % 4 = 0; }
step wu		{ UPDATE markvis SET v = 1 WHERE id % 4 = 1; }

session reader
step rseq	{ SELECT count(pad), sum(v) FROM markvis; }
step rindex	{ SET enable_seqscan = off; SET enable_bitmapscan = off; SELECT count(pad), sum(v) FROM markvis WHERE id > 0; RESET ALL; }
step rbitmap	{ SET enable_seqscan = off; SET enable_indexscan = off; SELECT count(pad), sum(v) FROM markvis WHERE id > 0; RESET ALL; }
step rsample	{ SELECT count(pad), sum(v) FROM markvis TABLESAMPLE system (100); }
step rpoint	{ SELECT length(pad) FROM markvis WHERE id = 230; }

session ios
setup		{ SET enable_seqscan = off; SET enable_bitmapscan = off; }
step ri		{ SELECT count(id), max(id) FROM markvis WHERE id > 0; }

permutation ob oi wi rseq ri oi os oc rseq ri
permutation ob oi wi rindex ri oi oc rindex ri
permutation ob oi wi rbitmap ri oi oc rbitmap ri
permutation ob oi wi rsample rpoint ri oi oc rsample rpoint ri
# the old snapshot begins over marked pages, which the writer then changes
permutation rseq ri ob oi wd rseq ri oi os oc rseq ri
permutation rseq ri ob oi wu rseq ri oi os oc rseq ri
permutation wi rseq ri ob oi wd wu ri oi oc ri
