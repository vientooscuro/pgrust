# Errors of rows PostgreSQL does not read

A plan here may run a part of the statement before PostgreSQL would, or where PostgreSQL never does. What is kept: the rows
are PostgreSQL's, a call that acts (a volatile or user function, a write, a lock) never runs ahead this way, and where such
a part may act the statement is refused (0A000). NOT a surface: an error such a part raises, which PostgreSQL would raise
later, in favour of another, or not at all. The forms below are known.

## A one-time condition over a subquery

A condition with no column of its query is tested once, before the query below it starts. When it holds a subquery, what
fills a sort, a hash table or an aggregate below it has run by then:

```sql
CREATE TABLE a (id int, g int);
INSERT INTO a SELECT i, i % 5 FROM generate_series(1, 20) i;
SELECT * FROM (SELECT max(1 / (id - 3)) FROM a) x WHERE 7 IN (SELECT g FROM a);
```

PostgreSQL 19 returns no row, this server raises `division by zero`. The same holds for an expression in the key of a hash
join below a false condition.

## Aggregates with an ORDER BY of their own

A hashed or sorted aggregation reads all its input before it finishes the first group, and grouping sets finish their groups
in an order of their own. An aggregate with an ORDER BY sorts and folds when its group is finished, so of two errors in one
statement another may come first than in PostgreSQL:

```sql
SET enable_hashagg = off;
SELECT g, jsonb_object_agg(nullif(id, 2)::text, 1 / (id - 9) ORDER BY id) FROM a GROUP BY GROUPING SETS ((g), ()) ORDER BY g;
```

PostgreSQL 19 raises `field name must not be null`, this server `division by zero`. Under a LIMIT the error may be one of a
group PostgreSQL would not have reached.

## A subquery over a UNION ALL or a partitioned table

A subquery with no column of the query around it runs once, and an EXISTS or a LIMIT over a UNION ALL, an inheritance tree or
a partitioned table reads every arm to its end where PostgreSQL stops at the first row it needs:

```sql
SELECT EXISTS (SELECT FROM (SELECT id FROM a UNION ALL SELECT g FROM a) x WHERE 1 / (id - 20) <> 7);
```

PostgreSQL 19 returns true, this server raises `division by zero`.

## An error not raised: a negative bound over an empty hash table

The other way round: a hash join whose table is empty skips its outer side here, as PostgreSQL's first run does. Run again for
an outer row, PostgreSQL reads the bounds of a LIMIT on that side first:

```sql
SELECT (SELECT count(*) FROM (SELECT * FROM a WHERE id > 99 + x.id) y JOIN (SELECT id FROM a ORDER BY g OFFSET -1) z ON y.id = z.id)
FROM a x;
```

PostgreSQL 19 raises `OFFSET must not be negative`, this server returns zeros. To raise it: only where PostgreSQL rescans the join
(not in the first generation of a recursive query, not below a sort or an aggregate it keeps whole), and by evaluating the
bounds alone, never by reading the side.
