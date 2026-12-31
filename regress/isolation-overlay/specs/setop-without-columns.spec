# A set operation without columns has only each side's row count. A side that ended inside a window (a LIMIT, a merge join
# whose other input ran out) lost the window's rows; an empty one was looked for in memory a hash table had used. Expected output from PostgreSQL 19.
setup
{
  CREATE TABLE stz_a (v int); INSERT INTO stz_a SELECT generate_series(0, 6);
  CREATE TABLE stz_b (v int); INSERT INTO stz_b SELECT i % 5 FROM generate_series(0, 40) i;
  CREATE TABLE stz_e (v int); ANALYZE stz_a; ANALYZE stz_b; ANALYZE stz_e;
}
teardown { DROP TABLE stz_a, stz_b, stz_e; }

session s
step exceptall { SELECT count(*) FROM (SELECT FROM stz_a a JOIN stz_b b ON a.v = b.v EXCEPT ALL SELECT FROM stz_e) q; }
step exceptrev { SELECT count(*) FROM (SELECT FROM stz_e EXCEPT ALL SELECT FROM stz_a a JOIN stz_b b ON a.v = b.v) q; }
step interall { SELECT count(*) FROM (SELECT FROM stz_a a JOIN stz_b b ON a.v = b.v INTERSECT ALL SELECT FROM stz_e) q; }
step interempty { SELECT count(*) FROM (SELECT FROM stz_a a JOIN stz_b b ON a.v = b.v WHERE a.v < 0 INTERSECT ALL SELECT FROM stz_b) q; }
step excepted { SELECT count(*) FROM (SELECT FROM stz_a a JOIN stz_b b ON a.v = b.v EXCEPT SELECT FROM stz_e) q; }
step grouped { SELECT count(*) FROM (SELECT FROM (SELECT v, count(*) FROM stz_a GROUP BY v) x EXCEPT ALL SELECT FROM stz_e) q; }
step both { SELECT count(*) FROM (SELECT FROM stz_a a JOIN stz_b b ON a.v = b.v EXCEPT ALL SELECT FROM stz_a a JOIN stz_b b ON a.v = b.v WHERE a.v = 1) q; }
step lateral { SELECT o.v, (SELECT count(*) FROM (SELECT FROM stz_a a JOIN stz_b b ON a.v = b.v WHERE a.v < o.v EXCEPT ALL SELECT FROM stz_b WHERE v > o.v + 2) q) FROM stz_a o ORDER BY 1; }
step top { SELECT FROM stz_a a JOIN stz_b b ON a.v = b.v EXCEPT ALL SELECT FROM stz_e; }
step limited { SELECT count(*) FROM ((SELECT FROM stz_b LIMIT 5) EXCEPT ALL SELECT FROM stz_e) q; }
step limits { SELECT count(*) FROM ((SELECT FROM stz_b LIMIT 5) INTERSECT ALL (SELECT FROM stz_b LIMIT 3)) q; }
step limitright { SELECT count(*) FROM (SELECT FROM stz_b EXCEPT ALL (SELECT FROM stz_b LIMIT 7)) q; }
step limitdist { SELECT count(*) FROM ((SELECT FROM stz_b LIMIT 5) EXCEPT SELECT FROM stz_e) q; }
step limitrows { (SELECT FROM stz_b LIMIT 2) EXCEPT ALL SELECT FROM stz_e; }
step limitouter { SELECT o.v, (SELECT count(*) FROM (SELECT FROM stz_b EXCEPT ALL (SELECT FROM stz_b LIMIT o.v)) q) FROM stz_a o ORDER BY 1; }
step limitjoin { SELECT count(*) FROM ((SELECT FROM stz_a a JOIN stz_b b ON a.v = b.v LIMIT 11) EXCEPT ALL SELECT FROM stz_b WHERE v > 3) q; }
step leftjoin { SELECT count(*) FROM (SELECT FROM stz_a a LEFT JOIN stz_b b ON a.v = b.v EXCEPT ALL SELECT FROM stz_e) q; }
step nohash { SET enable_hashjoin = off; }
step merge { SET enable_nestloop = off; }

permutation exceptall exceptrev interall interempty excepted grouped both lateral top limited limits limitright limitdist limitrows limitouter limitjoin leftjoin nohash exceptall exceptrev interall interempty excepted grouped both lateral top limited limits limitright limitdist limitrows limitouter limitjoin leftjoin merge exceptall exceptrev interall interempty excepted grouped both lateral top limited limits limitright limitdist limitrows limitouter limitjoin leftjoin
