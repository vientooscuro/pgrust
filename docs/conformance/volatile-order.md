# The order of volatile calls between two plans of one statement

PostgreSQL documents no order between the calls two subplans of a statement make to a volatile function, and its own
order follows the plan. What is kept here: each subplan calls the function as often as in PostgreSQL 19, and in the same
order within itself.

NOT a surface: how the calls of one subplan fall between those of another. A MATERIALIZED CTE read as a write's source is
filled whole before the first row is written, where PostgreSQL pulls a row of it for each row written:

```sql
WITH s AS MATERIALIZED (SELECT id, nextval('sq') AS n FROM d),
     w AS (UPDATE a SET v = (WITH c AS MATERIALIZED (SELECT v + 0 * nextval('sq') AS v FROM b WHERE b.k = a.k)
                             SELECT sum(v) FROM c)
           FROM s WHERE s.id = a.id RETURNING a.id, s.n)
SELECT * FROM w;
```

PostgreSQL 19 gives `n` the values 2, 6, 10 (three rows of `b` between two rows of `s`), this server 2, 3, 4; both take
twelve values from the sequence. A gate compares such numbers as a set, or the sequence's last value.
