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

## The order of two writes

A row two writes of one statement both reach is written by the first; the other finds it changed by its own command and
leaves it (`TM_SelfModified`; `MERGE` and `ON CONFLICT` raise). PostgreSQL's order is its plan's: the statement's own write
pulls the CTEs it reads, and those nothing reads run after it, the later one first. Two writes that may touch one row (one
relation, a leaf one of them may route a row to), or one of which fires a trigger as its rows go or as it starts, on any
relation or leaf it writes (its function may read or write any table), are served only where the order here is proven
that (lowerv4 `ops/modifytable/write_order.rs` `data`), else refused.

NOT a surface: the order of writes that share no relation, unless a sequence or another `VOLATILE` function they both call
shows it, or both raise: the statement fails either way, by the error of the write that runs first here. CTEs nothing reads run in PostgreSQL's order there too where they can (post.rs `tails`).

## The order of two writes' triggers

PostgreSQL queues the row events of a statement as its rows go and fires a ModifyTable's statement triggers at its own start
and end. Two writes of one statement that both fire triggers are served where the order here is proven the same (lowerv4
`ops/modifytable/write_order.rs`, `post.rs`): one reads the other's `RETURNING` rows, which are at most one or read to the end
first; or nothing reads either, and the later CTE runs first. Where PostgreSQL may never pull the CTE (a hash or a sorted merge inner beside an empty
outer) the plan is refused, and another plan of the statement may serve it in the order PostgreSQL gives that plan. Any other pair is refused (D2605), two writes of one table
among them.
