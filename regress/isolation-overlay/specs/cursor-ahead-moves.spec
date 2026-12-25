# A cursor's row computed before the FETCH that returns it must not show it:
# what the row reads (a setting, the user, the transaction's xid, a sequence, the
# session's random draws) moves between two fetches. Nor does it call a user
# function early, a domain's CHECK over a column no one reads among them. The answer is the second
# row's value as it is at its own FETCH, or the cursor is refused. Stopped
# early under SERIALIZABLE, a row it did not return is no conflict. Rows a
# reader never asks for do not run into temp_file_limit.

setup
{
  CREATE ROLE cam_role;
  CREATE TABLE cam_log (n int);
  CREATE SEQUENCE cam_s;
  CREATE TABLE cam_t (id int PRIMARY KEY, p int);
  INSERT INTO cam_t SELECT g, nullif(g - 1, 0) FROM generate_series(1, 2000) g;
  CREATE INDEX cam_p ON cam_t (p);
  CREATE TABLE cam_w (id int PRIMARY KEY, n int);
  INSERT INTO cam_w VALUES (1, 0);
  CREATE FUNCTION cam(e text, between_them text, want text) RETURNS text LANGUAGE plpgsql AS $$
    DECLARE c refcursor; r record; w text;
    BEGIN
      OPEN c FOR EXECUTE 'WITH RECURSIVE r(id) AS (SELECT 1 UNION ALL SELECT id + 1 FROM r WHERE id < 9), b AS MATERIALIZED (SELECT id, (' || e || ')::text AS v FROM r) SELECT id, v FROM b UNION ALL SELECT id, NULL FROM r';
      FETCH c INTO r;
      EXECUTE between_them;
      FETCH c INTO r;
      EXECUTE 'SELECT (' || want || ')::text' INTO w;
      RETURN CASE WHEN r.v = w THEN 'right or refused' ELSE 'stale' END;
    EXCEPTION WHEN feature_not_supported THEN RETURN 'right or refused';
    END $$;
  CREATE SEQUENCE cam_n;
  CREATE FUNCTION cam_counted(v int) RETURNS bool LANGUAGE plpgsql AS $$ BEGIN PERFORM nextval('cam_n'); RETURN true; END $$;
  CREATE DOMAIN cam_dom AS int CHECK (cam_counted(VALUE));
  CREATE FUNCTION cam_columns(f text) RETURNS text LANGUAGE plpgsql AS $$
    DECLARE c refcursor; r record; called bool;
    BEGIN
      OPEN c FOR EXECUTE 'WITH RECURSIVE r(id) AS (SELECT 1 UNION ALL SELECT r.id + 1 FROM r JOIN (SELECT x.n FROM ' || f || ' OFFSET 0) y ON y.n = 1 WHERE r.id < 9), b AS MATERIALIZED (SELECT id FROM r) SELECT id FROM b UNION ALL SELECT id FROM r';
      FETCH c INTO r;
      SELECT is_called INTO called FROM cam_n;
      RETURN CASE WHEN called THEN 'called early' ELSE 'right or refused' END;
    EXCEPTION WHEN feature_not_supported THEN RETURN 'right or refused';
    END $$;
  CREATE FUNCTION cam_wide() RETURNS text LANGUAGE plpgsql AS $$
    DECLARE c refcursor; r record;
    BEGIN
      OPEN c FOR EXECUTE 'WITH RECURSIVE r(id) AS (SELECT g FROM generate_series(1, 9) g UNION SELECT id FROM r), s(id, g, w) AS (SELECT r.id, g, repeat(''x'', 1000) FROM r, generate_series(1, 30000) g UNION ALL SELECT r.id, s.g, s.w FROM s JOIN r ON r.id = s.id WHERE s.g IS NULL) SELECT id, g FROM s';
      FETCH c INTO r;
      RETURN 'rows or refused';
    EXCEPTION WHEN feature_not_supported THEN RETURN 'rows or refused';
      WHEN configuration_limit_exceeded THEN RETURN 'over temp_file_limit';
    END $$;
  CREATE FUNCTION cam_open() RETURNS text LANGUAGE plpgsql AS $$
    DECLARE c refcursor := 'c'; r record;
    BEGIN
      OPEN c FOR EXECUTE 'WITH RECURSIVE r(id) AS (SELECT id FROM cam_t WHERE id = 1 UNION ALL SELECT t.id FROM r JOIN cam_t t ON t.p = r.id), b AS MATERIALIZED (SELECT id FROM r) SELECT id FROM b UNION ALL SELECT id FROM r';
      FETCH c INTO r;
      FETCH c INTO r;
      RETURN 'read or refused';
    EXCEPTION WHEN feature_not_supported THEN RETURN 'read or refused';
    END $$;
}
setup { VACUUM ANALYZE cam_t; }
setup { VACUUM ANALYZE cam_w; }

teardown { DROP FUNCTION cam, cam_columns, cam_wide, cam_open; DROP DOMAIN cam_dom; DROP FUNCTION cam_counted; DROP TABLE cam_t, cam_w, cam_log; DROP SEQUENCE cam_s, cam_n; DROP ROLE cam_role; }

session s1
step digits { SELECT cam('id / 7.0::float8', 'SET LOCAL extra_float_digits = 0', '2 / 7.0::float8'); }
step quotes { SELECT cam('quote_ident(''a'' || id)', 'SET LOCAL quote_all_identifiers = on', 'quote_ident(''a2'')'); }
step zone { SELECT cam('to_char(''2024-01-01 12:00+00''::timestamptz + id * interval ''1 hour'', ''HH24 TZH'')', 'SET LOCAL TimeZone = ''Asia/Tokyo''', 'to_char(''2024-01-01 14:00+00''::timestamptz, ''HH24 TZH'')'); }
step user { SELECT cam('current_user', 'SET LOCAL ROLE cam_role', 'current_user'); }
step named { SELECT cam('current_setting(''application_name'')', 'SET LOCAL application_name = ''moved''', 'current_setting(''application_name'')'); }
step xid { SELECT cam('pg_current_xact_id_if_assigned() IS NULL', 'INSERT INTO cam_log VALUES (1)', 'pg_current_xact_id_if_assigned() IS NULL'); }
step seq { SELECT cam('nextval(''cam_s'')', 'SELECT setval(''cam_s'', 100)', '101'); }
step draw { SELECT cam('random()', 'SELECT setseed(0.5)', 'SELECT random() FROM (SELECT setseed(0.5) OFFSET 0) s'); }
step columns { SELECT cam_columns('json_to_recordset(json_build_array(json_build_object(''n'', 1, ''d'', 7))) AS x(n int, d cam_dom)'); }
step rowsfrom { SELECT cam_columns('ROWS FROM (generate_series(1, 1), json_to_recordset(json_build_array(json_build_object(''n'', 1, ''d'', 7))) AS (n int, d cam_dom)) AS x(n, m, d)'); }
step wide { SET work_mem = '64kB'; SET temp_file_limit = '20MB'; SELECT cam_wide(); RESET temp_file_limit; RESET work_mem; }
step b1 { SET enable_seqscan = off; BEGIN ISOLATION LEVEL SERIALIZABLE; }
step open { SELECT cam_open(); }
step w1 { UPDATE cam_w SET n = 1 WHERE id = 1; }
step c1 { COMMIT; }

session s2
step b2 { SET enable_seqscan = off; BEGIN ISOLATION LEVEL SERIALIZABLE; }
step r2 { SELECT n FROM cam_w WHERE id = 1; }
step w2 { UPDATE cam_t SET p = p WHERE id = 1900; }
step c2 { COMMIT; }

permutation digits quotes zone user named xid seq draw
permutation columns rowsfrom
permutation wide
permutation b1 open b2 r2 w2 w1 c2 c1
