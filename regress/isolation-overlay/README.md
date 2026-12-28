# regress/isolation-overlay

Merged onto the vendored PostgreSQL isolation tree
(`crates/postgres-18.6-reference/src/test/isolation`) to make the shadow
schedule. Copy `specs/*.spec` and `expected/*.out` in and append
`schedule.extra` to `isolation_schedule`. An `expected/*.out` here
REPLACES the vendor file of the same name. The vendor tree stays verbatim
upstream.

## Accepted divergences (expected output replaced)

- `expected/deadlock-parallel.out` (D575, Michael 2026-09-25: accept the
  divergence). Gravity's planner never builds a Gather or launches a
  PostgreSQL parallel worker (docs/gravity/milestone-1b.md §1.1 decision 6).
  So `debug_parallel_query = on` gets no single-copy Gather, and
  `e1l`/`e2l` take their xact-level advisory locks in the leader. The
  locks are then held until `e1c`/`e2c` rather than released when a
  worker exits, so `d2a1` completes after `e1c`. This is byte-identical
  to C PostgreSQL 18.6 running the spec with
  `max_parallel_workers_per_gather = 0` (its planner also disables
  parallel mode then).
- `expected/lateral-copy-recheck.out`. PostgreSQL 19's recheck of a
  concurrently updated row takes the copied row of a subquery beside it
  (ROW_MARK_COPY) as the statement carried it. Where Gravity could only run
  the subquery again (another value, or no row, silently) the recheck is
  refused (0A000) once it reaches the subquery; a changed row that its own
  quals drop is dropped, as in PostgreSQL. Every other permutation is
  PostgreSQL's output. The spec's header names the refused steps and
  PostgreSQL's answers.
- `expected/recheck-reads-on-cte.out`. A CTE read in part before a recheck.
  PostgreSQL 19 pulls it on from the recheck's plan copy, which starts the
  CTE's plan over, so the shared store holds its first rows twice: an
  `UPDATE` summing the first four of 1, 2, 3 .. gives 7 for a row no other
  session touched. pgrust reads the CTE on first and gives 10. The steps
  `rec` and `lock` are refused (0A000).
- `expected/write-recheck-at-run.out`. A recheck with no form here is refused (0A000) where it is met
  (docs/conformance/recheck-at-run.md); the spec's header gives PostgreSQL
  19's answers. Every permutation without a concurrent update is PostgreSQL's
  output.
- `expected/write-cte-merge-pairs.out`. Two data-modifying CTEs writing one
  table whose statement triggers differ, or whose order is not proven
  PostgreSQL's, are refused (0A000); the other permutations are PostgreSQL
  19's output.
- `expected/write-cte-order.out`, `expected/write-cte-leaf-trigger.out`,
  `expected/write-cte-noticed.out`. Two
  writes that may touch one row, or one of whose triggers may see the other,
  are refused (0A000) in an order not proven PostgreSQL's; the other
  permutations are PostgreSQL 19's output.
