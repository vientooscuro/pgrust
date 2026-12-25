# A cast from void: void_out gives the empty string for a call's result, wherever
# the cast is evaluated.

setup
{
  CREATE FUNCTION vc_f(i int) RETURNS void LANGUAGE plpgsql AS $$ BEGIN END $$;
  CREATE TABLE vc_t AS SELECT g AS id FROM generate_series(1, 3) g;
}

teardown { DROP TABLE vc_t; DROP FUNCTION vc_f; }

session s1
step types { SELECT vc_f(1)::text = '' AS t, vc_f(1)::varchar(3) = '' AS v, '<' || vc_f(1)::char(4) || '>' AS c, vc_f(1)::name = '' AS n, '<' || vc_f(1) || '>' AS cat, vc_f(1) IS NULL AS isnull; }
step order { SELECT id FROM vc_t ORDER BY pg_sleep(0)::text, id; }
step rows  { SELECT id, length(vc_f(id)::text) FROM vc_t WHERE vc_f(id)::text = '' ORDER BY id; }
step group { SELECT vc_f(id)::text = '' AS empty, count(*) FROM vc_t GROUP BY vc_f(id)::text; }
step aggs  { SELECT count(vc_f(id)::text), max(length(vc_f(id)::text)), string_agg(vc_f(id)::text, ',') FROM vc_t; }
step cases { SELECT id, CASE WHEN id > 1 THEN vc_f(id)::text ELSE 'one' END AS c FROM vc_t ORDER BY id; }

permutation types order rows group aggs cases
