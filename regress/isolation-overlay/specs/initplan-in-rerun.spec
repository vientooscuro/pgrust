# An InitPlan inside another, and one beside a hashed subquery, whose plans a subquery that runs again for each outer row
# reads: each is evaluated again only where a parameter it reads changed. The expected output is what PostgreSQL 19 printed.

setup
{
  CREATE TABLE iir_p(id int PRIMARY KEY); INSERT INTO iir_p VALUES (1), (2), (3), (4);
  CREATE TABLE iir_t(p int, gen int, ok text); INSERT INTO iir_t VALUES (1, 1, 'y'), (1, 2, 'n'), (1, 2, 'y'), (2, 1, 'y'), (3, NULL, 'n');
  CREATE INDEX iir_t_p ON iir_t(p, gen); CREATE TABLE iir_r(gen int); INSERT INTO iir_r VALUES (2), (NULL);
  ANALYZE iir_p; ANALYZE iir_t; ANALYZE iir_r;
}

teardown
{
  DROP TABLE iir_p, iir_t, iir_r;
}

session s
step inner	{ SELECT (SELECT array_agg(s.n ORDER BY p.id) FROM iir_p p CROSS JOIN LATERAL (SELECT count(*) AS n FROM iir_t a WHERE a.p = p.id AND a.gen = (SELECT max(b.gen) FROM iir_t b WHERE b.p = p.id)) s) AS n; }
step beside	{ SELECT p.id, (SELECT CASE WHEN NOT EXISTS (SELECT 1 FROM iir_t t WHERE t.p = p.id AND (t.ok <> 'y' OR NOT EXISTS (SELECT 1 FROM iir_r r WHERE r.gen = t.gen))) THEN sum(e.gen) END FROM iir_t e WHERE e.p = p.id) FROM iir_p p ORDER BY 1; }
step in_null	{ SELECT p.id, (SELECT CASE WHEN EXISTS (SELECT 1 FROM iir_t t WHERE t.p = p.id AND (t.ok = 'n' OR t.gen NOT IN (SELECT r.gen FROM iir_r r))) THEN count(*) END FROM iir_t e WHERE e.p = p.id) FROM iir_p p ORDER BY 1; }

permutation inner beside in_null
