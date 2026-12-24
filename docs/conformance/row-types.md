# A plan over a table of other column types

A plan reads and writes a table's columns as the types the table had when the
plan was made. Normally it is made anew when the table changes. A plan can
still meet other types: a view's, a rule's or a function body's stored
expression over a column whose `pg_attribute` row a superuser edited, or a plan
whose invalidation was missed.

PostgreSQL finds this while it runs the plan: `CheckVarSlotCompatibility` at
the first row an expression reads (42804, or 42703 for a dropped column),
`ExecCheckPlanOutput` and `ExecBuildUpdateProjection` when a write starts
(42804). pgrust asks the same questions, with the same errors, where the
program of the plan is lowered (`gravity_exec::admit::row_types`): a program
reads the table's bytes by the table's layout, so it must not run at all.

Differences, both deliberate:

- The error comes before the first row. An empty table, or a scan that finds
  nothing, raises it too; PostgreSQL returns no rows.
- Every column the plan reads is checked, also one that is only passed on. A
  join that hands a column up unread runs on PostgreSQL 19: it answers in the
  old type, or crashes the server when the bytes are no value of it (`numeric`
  to `int`). pgrust raises 42804.
- So is the key of an index scan. PostgreSQL compares it by the plan's operator
  unchecked: a `name` key over a column that is `text` now finds no row that is
  there. pgrust raises 42804.

`EXPLAIN` without `ANALYZE` prints such a plan, as PostgreSQL's does. No program
is made for it.

Checked by `scripts/stale-columns.py`.
