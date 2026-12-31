# A write fed by a union

`INSERT .. SELECT .. UNION ALL ..`: PostgreSQL runs one arm after another and writes each row as it comes, so a function a
later arm calls may see the rows of the arms before it. pgrust usually fills every arm before the first row is written. That
is the same unless an arm after the first calls something the write can move: a user function not declared IMMUTABLE, the
transaction's id or snapshot, a sequence, a VOLATILE builtin (decompose `rerun.rs` `source_moves`; not a random draw or the
clock).

NOT a surface: such a call every arm so far asks for with each row it hands on, in an InitPlan whose value then stays. It is
answered before the first row is written either way.

An `INSERT` whose later arms move is served by running it inside the arms, in PostgreSQL's order, where each arm after the
first is a sequential, index or index-only scan, an Append of those, or a projection or subquery scan over one, and what it
asks is a bare `(SELECT f())` each of its rows asks for (`arms_carry`):

    INSERT INTO t SELECT id FROM a WHERE tenant = (SELECT current_tenant())
    UNION ALL SELECT id FROM b WHERE tenant = (SELECT current_tenant());

Where pgrust refuses (`0A000`) and PostgreSQL 19 answers, `f` such a function, in an arm after the first:

- The arm is read by a bitmap scan, `.. UNION ALL SELECT id FROM b WHERE tenant = (SELECT f())` with an index on `tenant`
  and many rows to a tenant.
- The arm joins, `.. UNION ALL SELECT b.id FROM b JOIN c USING (id) WHERE b.tenant = (SELECT f()) AND c.tenant = (SELECT f())`.
- The arm sorts, groups, limits, has a one-time filter, a SubPlan, a CTE or a function scan.
- The arm calls `f` without the sub-select, for each row, or its InitPlan is more than `SELECT f()`.
- The statement is an `UPDATE`, `DELETE` or `MERGE` over such a union, or has a writing CTE.

- The arm reads the session where the target has code that may change it for a row: a BEFORE or INSTEAD OF ROW trigger, a
  CHECK or a generated column of the target or a partition of it whose function is not proven to act on nothing, or an
  expression of the write such as RETURNING. What reads the session: `current_setting`, the current role and its privileges,
  and what follows DateStyle, TimeZone, IntervalStyle, search_path, lc_* or extra_float_digits (`to_char`, a cast of a date,
  a timestamptz, an interval or a float to text). Without such code in the target it is served.

A function that only reads tables and is declared STABLE cannot see the write, as its queries use the statement's snapshot;
pgrust does not prove that yet and counts it. Declaring a function IMMUTABLE that reads a table is no way around it.

Known wrong answer: a join above the union whose condition itself changes what an arm reads (`.. FROM (a UNION ALL b) s WHERE
t.k = s.k AND f(t.k)`, `f` calling `set_config`). PostgreSQL's plan is refused, and another plan of the statement, which reads
the arms to their end first, is run in its place: right for that plan, but not what PostgreSQL's gives.
