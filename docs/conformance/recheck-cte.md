# A CTE read by the recheck of a changed row

`UPDATE`, `DELETE`, `MERGE` and row locks recheck a row another session changed (EvalPlanQual). A subquery the recheck
evaluates may read a CTE of the statement. pgrust keeps one store per CTE, which the statement and its rechecks share, so a
CTE read in part is read on to its end by the statement before the recheck (exec `rerun/epq.rs` `forced`).

NOT a surface: when the rows past the ones read so far are produced. Such a CTE has no VOLATILE call, write, row lock or
user code, and an error of its plan is raised only when a reader gets to it.

Known difference: PostgreSQL 19 pulls such a CTE on from the recheck's copy of the plan, which starts the CTE over, so its
first rows go into the shared store twice and later readers see them (`regress/isolation-overlay` spec
`recheck-reads-on-cte`: the sum of 1 to 4 comes out as 7). pgrust gives the sum of the CTE's rows.

Where pgrust refuses (`0A000`) and PostgreSQL 19 answers:

- The recheck reads past the stored rows of a CTE with a VOLATILE call, a write, a row lock or user code in what its plan
  runs (lowerv4 `effects::cte_runs_on`): an error of the rows read on could not be held (unread-error.md).
- The recheck reads past the stored rows of a CTE that was read on by 262,144 rows (exec `ops/ctescan/proto.rs`
  `READ_ON_MOST`) and has not ended. The bound counts the rows read before rechecks over the whole statement; it stops a
  recursive CTE without an end that only a `LIMIT` in its readers bounds. A reader within the stored rows is served.
