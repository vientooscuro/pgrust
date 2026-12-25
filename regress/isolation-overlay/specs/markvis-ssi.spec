# Write skew between two serializable transactions that read through index-only scans over pages another session's read
# has marked all visible: such a read takes its predicate locks from the index and the page, not from the rows.

setup
{
  CREATE TABLE markssi (id int PRIMARY KEY, v int, pad text) WITH (autovacuum_enabled = off);
  INSERT INTO markssi SELECT g, 0, repeat('x', 200) FROM generate_series(1, 200) g;
}

teardown
{
  DROP TABLE markssi;
}

session marker
step rs		{ SELECT count(pad), sum(v) FROM markssi; }

session s1
setup		{ SET enable_seqscan = off; SET enable_bitmapscan = off; BEGIN ISOLATION LEVEL SERIALIZABLE; }
step r1		{ SELECT count(id) FROM markssi WHERE id BETWEEN 1 AND 100; }
step d1		{ DELETE FROM markssi WHERE id = 150; }
step i1		{ INSERT INTO markssi VALUES (1001, 1, 'one'); }
step c1		{ COMMIT; }

session s2
setup		{ SET enable_seqscan = off; SET enable_bitmapscan = off; BEGIN ISOLATION LEVEL SERIALIZABLE; }
step r2		{ SELECT count(id) FROM markssi WHERE id BETWEEN 101 AND 2000; }
step d2		{ DELETE FROM markssi WHERE id = 50; }
step c2		{ COMMIT; }

session after
step ra		{ SELECT count(*), max(id) FROM markssi; }

permutation rs r1 r2 d1 d2 c1 c2 ra
permutation rs r1 r2 i1 d2 c1 c2 ra
permutation rs r1 r2 d2 d1 c2 c1 ra
permutation rs r1 d1 r2 d2 c1 c2 ra
# marked between the reads and the writes
permutation r1 r2 rs d1 d2 c1 c2 ra
# no skew: one transaction only reads
permutation rs r1 r2 d1 c1 c2 ra
