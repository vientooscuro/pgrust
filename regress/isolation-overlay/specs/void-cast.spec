# A cast from void: void_out gives the empty string for a call's result, wherever
# the cast is evaluated. A LANGUAGE sql function's void is NULL, as a strict one's
# over NULL is, and so is its cast. void goes to string types and domains over
# them alone: any other target is refused.

setup
{
  CREATE FUNCTION vc_f(i int) RETURNS void LANGUAGE plpgsql AS $$ BEGIN END $$;
  CREATE FUNCTION vc_s(i int) RETURNS void LANGUAGE sql AS 'SELECT 1';
  CREATE FUNCTION vc_strict(i int) RETURNS void LANGUAGE plpgsql STRICT AS $$ BEGIN END $$;
  CREATE DOMAIN vc_d AS text;
  CREATE DOMAIN vc_short AS varchar(3) CHECK (VALUE = '');
  CREATE DOMAIN vc_full AS text CHECK (VALUE <> '');
  CREATE DOMAIN vc_nn AS text NOT NULL;
  CREATE TABLE vc_t AS SELECT g AS id FROM generate_series(1, 3) g;
}

teardown { DROP TABLE vc_t; DROP FUNCTION vc_f, vc_s, vc_strict; DROP DOMAIN vc_d, vc_short, vc_full, vc_nn; }

session s1
step types { SELECT vc_f(1)::text = '' AS t, vc_f(1)::varchar(3) = '' AS v, '<' || vc_f(1)::char(4) || '>' AS c, vc_f(1)::name = '' AS n, '<' || vc_f(1) || '>' AS cat, vc_f(1) IS NULL AS isnull; }
step order { SELECT id FROM vc_t ORDER BY pg_sleep(0)::text, id; }
step rows  { SELECT id, length(vc_f(id)::text) FROM vc_t WHERE vc_f(id)::text = '' ORDER BY id; }
step group { SELECT vc_f(id)::text = '' AS empty, count(*) FROM vc_t GROUP BY vc_f(id)::text; }
step aggs  { SELECT count(vc_f(id)::text), max(length(vc_f(id)::text)), string_agg(vc_f(id)::text, ',') FROM vc_t; }
step cases { SELECT id, CASE WHEN id > 1 THEN vc_f(id)::text ELSE 'one' END AS c FROM vc_t ORDER BY id; }
step nulls { SELECT vc_s(1)::text IS NULL AS s, vc_strict(NULL)::text IS NULL AS strict, vc_strict(1)::text = '' AS called, coalesce(vc_s(1)::varchar, 'null') AS v, 'x' || vc_s(1) AS cat; }
step nrows { SELECT id, coalesce(vc_s(id)::text, 'null') AS s FROM vc_t ORDER BY vc_s(id)::text NULLS FIRST, vc_strict(nullif(id, 2))::text NULLS FIRST, id; }
step dom   { SELECT '<' || vc_f(1)::vc_d || '>' AS d, '<' || vc_f(1)::vc_short || '>' AS short, vc_s(1)::vc_d IS NULL AS n; }
step drows { SELECT id, vc_f(id)::vc_short = '' AS short FROM vc_t ORDER BY vc_f(id)::vc_d, id; }
step full  { SELECT vc_f(id)::vc_full FROM vc_t; }
step nn    { SELECT vc_s(id)::vc_nn FROM vc_t; }
step arr   { SELECT vc_f(1)::text[]; }
step iarr  { SELECT vc_f(id)::int[] FROM vc_t; }
step int   { SELECT vc_f(1)::int; }
step json  { SELECT vc_f(id)::json FROM vc_t; }
step bytea { SELECT vc_f(id)::bytea FROM vc_t; }

permutation types order rows group aggs cases
permutation nulls nrows dom drows
permutation full nn arr iarr int json bytea
