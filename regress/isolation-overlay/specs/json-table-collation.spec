# Text compared in JSON_TABLE's document and PASSING values takes a collation as elsewhere in the query. The expected
# output is what PostgreSQL 19 printed.

setup
{
  CREATE TABLE jtc_t(id int, t text); INSERT INTO jtc_t VALUES (1, 'a'), (2, 'b'), (3, NULL);
}

teardown
{
  DROP TABLE jtc_t;
}

session s
step doc	{ SELECT id, o FROM jtc_t, JSON_TABLE(CASE WHEN t < 'b' THEN '[1]' ELSE '[2]' END, '$[*]' COLUMNS (o int PATH '$')) ORDER BY 1; }
step passing	{ SELECT id, o FROM jtc_t, JSON_TABLE(jsonb '[1, 2]', '$[*] ? ($z == true)' PASSING t = 'a' AS z COLUMNS (o int PATH '$')) ORDER BY 1, 2; }
step conflict	{ SELECT * FROM JSON_TABLE(CASE WHEN 'a' COLLATE "C" < 'b' COLLATE "POSIX" THEN '[1]' END, '$[*]' COLUMNS (o int PATH '$')); }

permutation doc passing conflict
