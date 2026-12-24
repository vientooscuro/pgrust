# Tie-ordering conformance rules

Ratified rules for the ordering and selection of rows that compare equal on all
sort keys. Origin: the gm-merge-tree work (`notes/gm-merge-tree.md`, ratified by
Michael 2026-07-07, associativity proof there); promoted here because multiple
lanes need a citable conformance doc. New tie rules are appended here as they are
ratified.

## Baseline: what is and is not a compatibility surface

`heap_compare_slots` (a direct port of nodeGatherMerge.c) returns 0 on equal sort
keys; there is no tie-break in the comparator, in C or in the port. Within-tie-group
output order falls out of binary-heap structure over racy run contents and is
nondeterministic run to run — in C exactly as in pgrust.

Guaranteed surfaces (what gates may byte-compare):
- Key order across tie groups.
- The multiset of rows per equal-key group.
- LIMIT/OFFSET boundaries, rescan output, EXPLAIN shape, EXPLAIN ANALYZE row counts.

NOT a surface: the order of rows within an equal-key group. No query can rely on
it; SQL-level byte-compare gates must project payloads that are pure functions of
the sort key, or use order-insensitive checksums (see
`scripts/gm-tree-parity-e2e.sh` for the split-gate pattern).

## Rule 1: GatherMerge canonical order (origin-index tie-break)

For parallel merge (flat heap or merge tree) over runs R_0..R_{N-1}, one per
reader, the canonical output M is the N-way merge that, among minimal-key heads,
emits the head with the lowest origin reader index. Within an equal-key group, M
is origin-ascending concatenation, preserving per-origin run order. Any 2-way
merge tree whose internal nodes apply the same lower-origin-wins rule emits
exactly M regardless of tree shape or leaf placement (proof:
`notes/gm-merge-tree.md` §"Canonical rule and associativity proof").

This is a canonicalization, not a description of the literal heap: the heap agrees
with M on key order and multiset-per-key-group; its within-group order is
structural. Verify oracles must use the flat reference merge WITH the origin
tie-break, not the literal heap.

## Rule 2: bounded top-k canonical survivors ((key, rowref) total order)

Context: zone-ordered adaptive scans (`docs/design/pgrcolumnar-zone-adaptive.md`).
Under `ORDER BY x LIMIT k`, when rows tie at the k-th key, the ORDER of emitted
ties is covered above — but the SELECTION of which tie rows survive the bound is
payload-visible. The historical bounded heap used strict discard with
heap-shape-dependent eviction, so survivorship was an arrival-order accident.

Ratified rule: the pgrcolumnar topk-ref bounded heap orders by the total order
(sort key, then rowref ascending), where rowref = (row_group << 32) | rg-global-row
is monotone in physical position. Consequences:

- Survivors of a boundary tie group are the physically-earliest rows of that
  group — a deterministic function of the data, independent of scan visitation
  order (physical or zone-adaptive), by construction.
- The total order has no ties, so bound-domination checks are exact: a granule
  whose zone bound EQUALS the heap floor's key cannot be skipped (it may hold an
  equal key with a smaller rowref); skipping requires strict key domination.
- The rule applies in both the physical-order and adaptive topk-ref modes, so
  differential gates compare like against like.

C conformance: C's bounded sort under LIMIT returns an arbitrary legal choice of
boundary ties; regress expected outputs and the analytic suites' result hashes are
green under nondeterministic tie handling and are therefore tie-insensitive surfaces.
Pinning a canonical survivor rule selects one C-legal answer deterministically and
cannot un-match them.

Implementation (fix-100m-engagement, 2026-07): the lane's zone-adaptive sort
feed arms this rule as its default relaxed-mode tie handling
(`TieMode::Rowref` in `lanev2::sort_feed`; `Tuplesort::arm_topk_rowref` +
`puttupleslot_rowref`, rowref stamped in the minimal tuple's `mt_padding`).
Survivors are the canonical physically-earliest tie members, deterministic
and visitation-order-independent — the cut-selection demotion (which at
100M-scale key densities fired on every execution of a top-N over a low-cardinality
timestamp key, re-feeding the
whole scan) is retired for the relaxed default. Note C's own bounded heap
does NOT keep first-arrived tie members (replace-top evicts whichever equal
member sits at the root, a heap-shape accident), so the canonical set is
C-LEGAL but not byte-equal to a given lane-off run at a boundary tie — the
surface this rule's C-conformance paragraph ratifies. Gates therefore
byte-compare keys, per-key-group multisets and LIMIT/OFFSET boundaries, and
count-gate the (single) boundary tie group; `PGRUST_LANE_ADAPTIVE_TOPK=
tracked` keeps the demote-on-either-trigger byte-exact channel, and rule
3's "CutSelection demotes in every mode" clause is superseded by this
implementation for the relaxed default. A rowref contract break (a put
without a rowref, or a spilled bounded sort) still demotes to the physical
re-feed. OFFSET caveat: a tie group straddling the OFFSET boundary makes
the post-skip window within-group-order-dependent; such shapes remain
covered only by the boundary-count gate.

Rule-2 application — agg-group top-k selection (lane-v2 topkfin, hot-c1,
2026-07): on the admitted `GROUP BY … ORDER BY <int8 finalfn-none agg> LIMIT
k` shape (single sort column, bounded in-memory sort, relaxed mode only), the
lane selects the k surviving GROUPS on the raw compact-table states with a
bounded (key, insertion-row) total-order heap, then finalizes + forms tuples
for those k only (`nodeagg::topk_finalize_select`;
`lanev2::sort_feed_agg_topk_finalize`). The survivor set within the k-th
key's tie group is the first-arrived (group-birth-order) members —
deterministic and C-LEGAL under this rule's C-conformance paragraph, but not
byte-equal to a given lane-off run at a boundary tie (C's bounded heap keeps
a heap-shape-arbitrary subset of the same tie group). Gates count-gate the
boundary tie group exactly as for the scan-side rowref selection; the emitted
k rows are then fully ordered by the downstream bounded sort, so key order
and per-key-group multisets are exact. NULL order keys never take this path
(a NULL transvalue bails the pass before any side effect);
`PGRUST_LANE_ADAPTIVE_TOPK=tracked`/`0` and `PGRUST_LANE_V2_TOPKFIN=0` keep
the pre-existing byte-exact channels.

## Rule 3: relaxed retained-tie order for lane adaptive top-N (ratified 2026-07-12)

Context: the lane-v2 zone-ordered adaptive top-N sort feed
(`crates/backend/executor/execmain/src/lanev2.rs`, lane-v2-orderedscan /
lane-v2-relaxedtopk). The adaptive granule walk changes ARRIVAL order at the
bounded heap; with an unstable in-memory sort, the emit order of retained
equal-full-key rows is arrival-dependent.

Shape class: `ORDER BY <keys> LIMIT k` over a pgrcolumnar scan where some visible
output byte is NOT determined by the sort keys (payload-visible), the bounded
sort stays in memory, and full-key tie groups are retained inside the emitted
prefix. Examples: `SELECT phrase FROM t WHERE phrase <> '' ORDER BY ts LIMIT 10`
over a table sorted by a coarse timestamp (the armed walk skips 1204 of 1238
granules at 10M rows, with a boundary tie on `ts` at every execution), and
`SELECT * FROM t WHERE ... ORDER BY ts LIMIT 10`, where every column is
payload-visible.

Ratified rule (Michael, 2026-07-12: "different order is fine — relaxed
mode"): the default adaptive mode accepts the produced order WITHIN a
retained equal-full-key tie group instead of demoting to a physical re-feed.
The guaranteed surfaces are unchanged from the baseline section: key order
across tie groups, the multiset of rows per equal-key group, and LIMIT/OFFSET
boundaries. In particular the SELECTED SET stays exact: a CUT-SELECTION
trigger (which rows made the LIMIT cut is arrival-dependent — the tuplesort's
boundary-tie tracking, `TopkTieAmbiguity::CutSelection`) still demotes to the
byte-exact physical re-feed in every mode. `PGRUST_LANE_ADAPTIVE_TOPK=
tracked` (demote on either trigger) and `=0` remain the byte-exact channels.

Gate consequences (tie-group normalization — sort-normalize rows within
equal-sort-key groups on both sides before diffing):
- `scripts/lane-adaptivetopk-e2e.sh`: the relaxed default arm diffs
  tie-normalized against lane-off; off/kill/invisible/tracked arms stay raw
  byte-diffed; retained-tie SELECTION is additionally pinned by
  order-insensitive digest queries.
- `scripts/regress-order-compare.py`: `-- pgrust:stable-tie key=<cols>`
  implements per-tie-group normalization for annotated regress statements
  (exact key order across groups, multiset within groups).
- Result-hash comparisons: a query that projects its sort key is compared
  after tie-group normalization on that key; a query that does not project
  it (groups unrecoverable from the output) is compared by row count within
  the boundary tie group.

## Rule 4: a statement with no ORDER BY has no row order

The order of rows is not set by the query, so it is no surface at all: neither the order of the result, nor which rows a
bare LIMIT, a cursor's `FETCH n` or an Execute's max_rows takes. A gate over such a statement compares the whole set as
a multiset, and under a LIMIT the row count and each row's membership in the set without the LIMIT.

Where this differs from the rules above: there the query names an order and only rows equal under it may move.

Seen in the OzmaDB view census (cursor against PostgreSQL 19, 2026-12-24): of the 1348 views 23 return other rows or
another order. In 7 the rows of an equal-key group are in another order, in 11 a LIMIT cuts such a group at another row,
and 5 have no ORDER BY.

A cursor whose plan has no program runs another plan of its statement (plancache `ladder.rs`). Under this rule it may return
other rows of a bare LIMIT, and under rule 1 another order among rows equal under the ORDER BY; the ORDER BY itself holds. It
is refused where the statement leaves a trace (nextval, a user function, a volatile call), and where a row's error could come
at another FETCH: unless PostgreSQL's plan and the other one both read all their input for the first row (a Sort or a whole
Agg at the root, under a LIMIT and projections).

## Known difference: an error of a row read ahead of a cursor

A cursor over a recursive CTE read through another CTE reads the recursion whole at its first FETCH. An error of its term is
kept, and is the FETCH's where the statement has fewer rows before it than the FETCH asks for. Otherwise the FETCH is refused
(0A000), though PostgreSQL may return its rows (the error lies past them) or raise the error itself (the rows counted come
from a later arm of a UNION ALL, or the error is a hash build's, run before the term's first row). A cursor that
runs another plan (rule 4) is refused at any error before its last row. A `FETCH ALL` raises the error, as PostgreSQL does.
`scripts/cursor-ahead.py` ("raises at the fourth row") and `scripts/cursor-raises.py` show both.

## When a cursor's rows are read ahead at all

Reading ahead must not show. It is refused, at DECLARE, for a statement that writes, locks rows, runs user code, takes
sequence numbers or calls anything that answers otherwise at a later FETCH (the clock, random, statement_timestamp, the
transaction's xid, pg_cursors ..), unless PostgreSQL makes those calls at the first FETCH too; and under SERIALIZABLE, where a
row the cursor never takes would count as read (`serializable-locks.md`). It is refused at the FETCH, or at the COMMIT of a
WITH HOLD cursor, when a setting its expressions read has moved since the rows were computed: PostgreSQL gives the rows
returned before in the old setting and the rest in the new one. And it is refused past a bound on memory and on temp files.
`scripts/cursor-ahead.py` has a case of each.

## Note: ties inside an incremental sort's group (gravity)

Which rows of an equal-full-key tie group come first out of an Incremental Sort
is not a surface (baseline section) and is not PostgreSQL's here:

- PostgreSQL first sorts small batches that may span several prefix groups by the
  full key, and only then switches to sorting one large prefix group at a time by
  the remaining keys (nodeIncrementalSort.c). Gravity sorts every prefix group on
  its own by the full key.
- Keys ordered by a built-in compare keep std's sort, with a tie broken by arrival
  order inside the group. Keys whose comparator may reach user code use
  PostgreSQL's qsort over the group's rows in arrival order.

Key order, the multiset of rows per tie group and LIMIT/OFFSET boundaries of the
keys are PostgreSQL's.

## Known difference: which rows ON CONFLICT keeps above a hash join of several batches, or a GROUP BY

`INSERT .. SELECT .. ON CONFLICT` stores, skips or updates by the order its rows come in: the first row of a key wins, and a
`nextval` in the key goes to whichever row is next. Above the unmatched rows of a hash join's build (Hash Right, Full, Right
Anti Join) the rows are put into PostgreSQL's order (`lowerv4` `hashjoin/drain/pg_order.rs`), whatever fills the key, unless
the order cannot show (`rerun/spool/upsert.rs` `order_free`). Not PostgreSQL's order, so other rows may be kept:

- **A Hash Full Join of more than one batch.** The unmatched rows of its probe side carry no build key, so they are all placed
  in the first batch. A join of one batch is exact.
- **A hash join with no unmatched build rows to return (inner, left, semi, anti) of more than one batch.** Its rows come in the
  probe's order; PostgreSQL returns them batch by batch. The batch count follows `work_mem` and the planner's estimates.
- **A GROUP BY by hashing.** The groups come in gravity's order, not that of PostgreSQL's hash table.

An `ORDER BY` in the SELECT that orders every row gives the same rows in both.

## Known difference: a sequence after a failed bulk INSERT

A plain INSERT of many rows goes into a heap table in batches (`WritePlan::batch`), and a batch's rows are computed before the
first of them goes in. When each unique index of the table has a key column its own row's `nextval` fills, the statement
batches although it advances a sequence (`decompose` `unique_by_sequence`). If a row then meets a key the table already holds
(ids set by hand, a sequence behind its table, one that cycles), the statement fails with PostgreSQL's error, but the sequence
is ahead by the rest of the batch: 50 rows with id 5 taken leave `last_value` 50, PostgreSQL's is 5. Sequences promise no gapless
values, and a retry takes later ids here than there. Inserting such rows one by one would slow every bulk load of a table with
a serial or identity key.

## Rule 4: which of several source rows an UPDATE or DELETE writes from (ratified 2026-12-24)

`UPDATE t SET v = s.v FROM s WHERE s.id = t.id` with two rows of `s` for one row of `t` writes `t` once, from the source
row the plan hands on first. PostgreSQL does not say which ("only one of the join rows will be used to update the target
row, but which one will be used is not readily predictable"), and its choice moves with the plan. Under a merge join it is
the order a Sort leaves equal keys in, which is no surface by the baseline above.

NOT a surface: which of a target row's matching source rows gives the SET values and RETURNING's source columns. Example,
`s` holding (6, 60) and (6, 61), `t` holding id 6:

- PostgreSQL 19 writes 60 under a merge join and 61 under a hash join.
- pgrust writes the row PostgreSQL's hash join does under a hash join of the same shape (the drain's rows are put in its
  bucket order, lowerv4 `ops/hashjoin/drain/pg_order.rs`, which says what it does not place). Under a merge join it
  writes the first in arrival order of the equal keys.

Guaranteed surfaces, whatever the plan:

- The value written is one of the matching source rows', all of its columns from that one row.
- The target rows written and their count, each once; RETURNING's rows and target columns the SET does not take from `s`.
- A target row with one source row, or with none under an outer join, exactly.
- `MERGE` never chooses: a target row a second source row would change raises 21000, as PostgreSQL does.

A gate compares the written value of a target row with several source rows by membership, everything else exactly.
