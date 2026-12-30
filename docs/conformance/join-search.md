# Statements PostgreSQL finds no join order for

The join search is PostgreSQL's, with its failures. A grouping set over the output of a LATERAL subquery makes that output a
value computed at the subquery's own join. When it reads the nullable side of an outer join, the one legal order joins the
two joins whole:

```sql
CREATE TABLE a (x int);
CREATE TABLE b (q1 int, q2 int);
SELECT t.v, count(*) FROM a LEFT JOIN b ON a.x = b.q2 CROSS JOIN LATERAL (SELECT b.q1 FROM a u CROSS JOIN a w) t(v)
GROUP BY CUBE (t.v);
```

PostgreSQL 19 raises `failed to build any 4-way joins` (XX000), and so does this server: joining two joins of the same size,
the search passes over the first when nothing restricts it alone (`a LEFT JOIN b`) and does not look at the pair again from
the other side. The genetic search (`SET geqo_threshold = 2`) and `SET join_collapse_limit = 1` find the order in both.
