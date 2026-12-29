# A recheck refused where it is met

`UPDATE`, `DELETE`, `MERGE` and row locks recheck a row another session changed (EvalPlanQual). Not every plan has a recheck
here. Such a statement is served all the same, and the recheck is refused (`0A000`, "a recheck of a concurrently updated row
in a statement whose plan has no recheck", with the hint to retry) where a concurrent update is really met: nothing of the
statement stays, and run again it reads the new row. Under `REPEATABLE READ` and `SERIALIZABLE` the statement raises `40001`
first, as PostgreSQL's does: there is no recheck.

- Code: lowerv4 `rerun/epq/at_run.rs`. The lowering that refused is made again with the refusing write or lock marked: it
  takes no marks, never stops for the runner's recheck, and raises on the host's `WRITE_RECHECK`.
- Only the refusals named in `lifted` are lifted, and only for the write or lock they came from. Each guards the recheck
  alone:
  - what it would rerun: `READS_PRODUCT`, `EMIT_ONLY`, `RERUN_FIRST`, `BUILD_FIRST`, `NULL_SIDE`, `SUBLOCK_RUNNER`, `NOT_OWN`,
    `NEST_INNER`, `LIMIT_ABOVE`, `SUBPLAN_EPQ`, `OP_ABOVE`;
  - the row it would take: `COPY_MARK` and the scans `copy_kind` names, `SWAPPED`, `REJOINED`, `PARENT_REF`, `DEEP`;
  - the form of its redo: `ROWC_MERGE`, `ROWC_ROUTED`, `ROWC_SYS`, `HELD`, `TID`, `NEST_ROW`, `PROBE_ROW`, `CONFIRMS`, the
    locks' `SYS_*`;
  - the InitPlans it would arm: `ROWC_INITPLAN`, `INIT_BELOW`, `INIT_READ`;
  - a writer beside one that stops for the runner (rowop.rs `unserved`), and two forms where the junk columns give the
    position once nothing is rechecked (delete_built.rs `placed`, rowop_step.rs).
- Never lifted: which lock is which entry (`LOCK_INIT_*`, `SET_UNPAIRED`), a parent's locks (`FAMILY_*`, `ANALYZE_ARMS`),
  unknown trigger facts (`ROWC_BEFORE_ROW`), the order of two writes, their triggers' order, and any refusal not named.
- A write or row lock without a `LIMIT` or `ON CONFLICT` is planned again after a refusal (plancache `replannable`), and
  another plan may have a real recheck. The recheck moves only when none has: the search then asks once more, about the plan
  the statement had first and then the others by cost (plancache `GetAdmittedPlan`, exec `admit/last_resort.rs`).
- The server log names the reason of a program made so: `gravity lowerv4: refused .. ; served, its recheck refused at run
  time`.

Not served so: a lock of a partitioned or inheritance parent, of several relations, inside a nested loop's inner or a SubPlan;
a lock in a CTE the statement reads in part (PostgreSQL locks the rows its reader pulls).

## The order of a statement's writes

PostgreSQL runs the main plan first, which pulls a CTE only when and as far as it reads it. Then ExecPostprocessPlan runs
every ModifyTable not at its end, the later CTE first. BEFORE STATEMENT triggers fire at a ModifyTable's first call, AFTER
STATEMENT ones queue at its end, AFTER ROW events as its rows go.

A statement something in which may see that order runs in it (lowerv4 `ops/modifytable/pg_order.rs`), or is refused:

- It may see it: a call of code that may read or write a table, or of a builtin that runs a query, reads or sets a
  sequence's state, in any expression (`SET`, `VALUES`, `WHERE`, `RETURNING`, a default, a policy, a view's check, a `MERGE`
  action) or in a `CHECK` or a domain of a table or leaf written; one sequence two parts of the statement take numbers of, or
  `pg_notify` or an advisory lock in two parts; `set_config` anywhere, or a setting read beside code that may set it; the
  `cmin`, `xmax` or `cmax` of a relation another part writes; and, with two writes or more, a `BEFORE`,
  `INSTEAD OF` or statement trigger, or a transition table. A single writing CTE under a `SELECT` of builtins alone is not
  seen: such a `SELECT` reads the statement's snapshot.
- A user function, a trigger's too, sees nothing when its body proves it (hosts `order_sight.rs`): a `LANGUAGE sql` `SELECT`
  of expressions, or a PL/pgSQL body that only assigns variables and `NEW` fields, branches, returns and raises errors. Its
  expressions go through parse analysis and are judged as the statement's own. The proof is read again when a function, a
  cast, an operator or a type it looked up changes. A body it does not follow counts as code that sees.
- Where only an error shows the order (the numbers a CTE took before the main plan raised), PostgreSQL's order is taken when
  a form has it, and the statement is served without it otherwise.
- A builtin that runs its arguments' types' own functions (input and output, a cast to `json`) sees what those see: a domain's
  `CHECK`, a user's cast. A base type's C functions are taken as seeing nothing.
- A trigger function another session replaces while the statement waits for a row lock is judged as it was when the statement
  was lowered.
- It runs in it: the statement's own plan, then each CTE nothing reads, each bound at its turn (post.rs `groups`); such CTEs
  one after the other under a `SELECT` that sees nothing (`tails`); or every writing CTE pulled by its readers a row at a
  time, bound at its first pull and drained at the end (`pulled`, `in_step`); or in any form where one write's every row needs a
  row of the other and only row triggers and `CHECK`s see the order (`after`).
- Refused: a CTE read in part beside one nothing reads, two CTEs writing one relation, an InitPlan, a
  SubPlan or a union between a CTE and code that may see it; code at or below a join with it (above one it is served, beside
  one writing CTE and no statement trigger); a join that may end before the CTE beside statement triggers; a `MERGE` pulled.
- Known deviation: PL/pgSQL's `SELECT .. INTO` of a statement with a writing CTE runs the main plan past its first row, where
  PostgreSQL stops, so a function in it runs for rows PostgreSQL never makes. The value stored is the same.

Where nothing sees the order, a row two writes both reach still shows it: the first writes it, the other finds it changed by
its own command and leaves it. So does a unique key one frees and the other takes. Two writes of one table, or of tables one of
which may route a row to a leaf of the other, are served (`write_order.rs`):

- where the order here is PostgreSQL's (`data`, `pg_order.rs` `exact`): one reads the other first, nothing reads either, or a
  bare `SELECT` reads them in scalar subqueries one after the other;
- where they cannot meet but in a row (`apart`): an `INSERT` beside an `INSERT` or beside an `UPDATE` that changes no unique
  key (with `ON CONFLICT DO NOTHING` beside the `UPDATE` alone), two `UPDATE`s one of which changes none, a `DELETE` beside such an `UPDATE` or another `DELETE`. Two that may take one
  row are told so (`WritePlan::alone`), and the later refuses at the first row the other has taken:
  `gravity: refused (two writes of one statement reach one row ..)`, 0A000;
- else refused: an `INSERT` beside a `DELETE` or an `UPDATE` of a key, `ON CONFLICT DO UPDATE`, `MERGE`, a `RETURNING` of
  `ctid`.

NOT a surface: the order of writes that share nothing and that nothing sees. Where two of them raise, the statement fails by
the error of the one that runs first here; so where two writes' foreign keys are both violated and the plan has no form in
PostgreSQL's order. How often a `VOLATILE` function in a `WHERE` runs, and the row order within one
write, are the plan's in PostgreSQL too. A function declared `IMMUTABLE` in an index
expression, a generated column, a `CHECK` or a trigger's `WHEN` is taken at its word.

## The order of two writes' triggers

Two writes of one statement that both queue AFTER ROW events (a foreign key's among them), and nothing more, are served where the order here is proven the same (lowerv4
`ops/modifytable/write_order.rs`, `post.rs`): one reads the other's `RETURNING` rows, which are at most one or read to the end
first; or nothing reads either, and the later CTE runs first. Where PostgreSQL may never pull the CTE (a hash or a sorted merge inner beside an empty
outer) the plan is refused, and another plan of the statement may serve it in the order PostgreSQL gives that plan. Any other pair is refused (D2605), two writes of one table
among them.
