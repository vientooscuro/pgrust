# An INSERT over a UNION ALL whose arms sort, group or number their rows and may raise: the statement reads every arm to
# its end. The expected output is what PostgreSQL 19 printed.

setup
{
  CREATE TABLE uai_s(g int, v int, t text); INSERT INTO uai_s SELECT i % 5, i, 'v' || i FROM generate_series(1, 30) i;
  CREATE TABLE uai_d(g int, t text);
  CREATE TABLE uai_own(g int CHECK (g >= 0), t text, u text GENERATED ALWAYS AS (upper(t)) STORED); CREATE INDEX ON uai_own (lower(t)) WHERE g > 1;
  ANALYZE uai_s;
}

teardown
{
  DROP TABLE uai_s, uai_d, uai_own;
}

session s
step ordered	{ INSERT INTO uai_d SELECT g, t FROM uai_s WHERE g = 0 UNION ALL (SELECT DISTINCT ON (g) g, t FROM uai_s ORDER BY g, v DESC); }
step numbered	{ INSERT INTO uai_d SELECT g, t FROM uai_s WHERE g = 1 UNION ALL SELECT g, t FROM (SELECT g, t, row_number() OVER (PARTITION BY g ORDER BY v DESC) rn FROM uai_s) r WHERE rn = 1; }
step grouped	{ INSERT INTO uai_d SELECT g, max(t) FROM uai_s GROUP BY g UNION ALL SELECT v / g, t FROM uai_s WHERE g > 3 UNION ALL SELECT g, t FROM uai_d; }
step raised	{ INSERT INTO uai_d SELECT g, t FROM uai_s UNION ALL (SELECT DISTINCT ON (g) v / g, t FROM uai_s ORDER BY g, v); }
step rows	{ SELECT g, t, count(*) FROM uai_d GROUP BY g, t ORDER BY 1, 2; }
step own	{ INSERT INTO uai_own SELECT g, t FROM uai_s WHERE g = 0 UNION ALL (SELECT DISTINCT ON (g) g, t FROM uai_s ORDER BY g, v DESC); }
step own_rows	{ SELECT * FROM uai_own ORDER BY 1, 2; }

permutation ordered numbered grouped raised rows own own_rows
