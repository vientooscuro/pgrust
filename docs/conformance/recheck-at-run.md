# A recheck refused where it is met

`UPDATE`, `DELETE`, `MERGE` and row locks recheck a row another session changed (EvalPlanQual). Not every plan has a recheck
here. Such a statement is served all the same, and the recheck is refused (`0A000`, "a recheck of a concurrently updated row
in a statement whose plan has no recheck", with the hint to retry) where a concurrent update is really met: nothing of the
statement stays, and run again it reads the new row. Under `REPEATABLE READ` and `SERIALIZABLE` the statement raises `40001`
first, as PostgreSQL's does: there is no recheck.

- Code: lowerv4 `rerun/epq/at_run.rs`. The lowering that refused is made again with the refusing write or lock marked: it
  takes no marks, never stops for the runner's recheck, and raises on the host's `WRITE_RECHECK`. A refusal the second
  lowering meets too was not the recheck's, and the statement keeps it.
- A write or row lock without a `LIMIT` or `ON CONFLICT` is planned again after a refusal (plancache `replannable`), and
  another plan may have a real recheck. The recheck moves only on the last plan asked about (exec `admit/last_resort.rs`,
  which counts plancache's `RUNGS`), so a statement whose last plan the lowering does not take stays refused although its
  first plan would be served so.
- The server log names the reason of a program made so: `gravity lowerv4: refused .. ; served, its recheck refused at run
  time`.

Not served so: a lock of a partitioned or inheritance parent, of several relations, inside a nested loop's inner or a SubPlan;
a lock in a CTE the statement reads in part (PostgreSQL locks the rows its reader pulls).

## The order of two writes' triggers

PostgreSQL queues the row events of a statement as its rows go and fires a ModifyTable's statement triggers at its own start
and end. Two writes of one statement that both fire triggers are served where the order here is proven the same (lowerv4
`ops/modifytable/write_order.rs`, `post.rs`): one reads the other's `RETURNING` rows, which are at most one or read to the end
first; or nothing reads either, and the later CTE runs first. Any other pair is refused (D2605), two writes of one table
among them.
