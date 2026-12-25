# A read of freshly inserted, committed rows marks their full pages all visible, so that an index-only scan after it goes
# to the heap for the last, part-filled page alone: its Heap Fetches after one read by each road, and before any.
# The expected output is what PostgreSQL 19 printed.

setup
{
  CREATE TABLE markfetch (id int PRIMARY KEY, v int, pad text) WITH (autovacuum_enabled = off);
  CREATE FUNCTION markfetch_heap() RETURNS text LANGUAGE plpgsql AS $$
  DECLARE l text;
  BEGIN
    FOR l IN EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF) SELECT id FROM markfetch WHERE id > 0 LOOP
      IF l LIKE '%Heap Fetches%' THEN RETURN trim(l); END IF;
    END LOOP;
    RETURN 'not an index-only scan';
  END $$;
}

teardown
{
  DROP FUNCTION markfetch_heap();
  DROP TABLE markfetch;
}

session writer
step wi		{ INSERT INTO markfetch SELECT g, 0, repeat('x', 200) FROM generate_series(1, 1000) g; }
step wb		{ BEGIN; }
step wc		{ COMMIT; }

session reader
step rseq	{ SELECT count(pad) FROM markfetch; }
step rindex	{ SET enable_seqscan = off; SET enable_bitmapscan = off; SELECT count(pad) FROM markfetch WHERE id > 0; RESET ALL; }
step rbitmap	{ SET enable_seqscan = off; SET enable_indexscan = off; SELECT count(pad) FROM markfetch WHERE id > 0; RESET ALL; }
step rsample	{ SELECT count(pad) FROM markfetch TABLESAMPLE system (100); }

session ios
setup		{ SET enable_seqscan = off; SET enable_bitmapscan = off; }
step hf		{ SELECT markfetch_heap(); }

permutation wi hf hf
permutation wi rseq hf
permutation wi rindex hf
permutation wi rbitmap hf
permutation wi rsample hf
# not before the insert is over
permutation wb wi rseq wc hf
