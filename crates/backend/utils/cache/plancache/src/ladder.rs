//! Another plan for a statement Gravity refuses at its admission. The planner's
//! switches steer it away from the join and scan methods whose write forms the lowering may not take (`RUNGS`); each
//! rung's plan is built, and the cheapest one admitted is run. The refusal comes before the executor takes anything
//! (exec admit/entry), so nothing is undone. A write's rung is kept on the source: its later plans, generic or
//! custom, are built under it, until the statement is analyzed again. A plain read keeps none (`Search::Read`).
use super::*;
use types_nodes::Node;

/// The planner methods each rung turns off.
const RUNGS: &[&[&str]] = &[
    &["enable_mergejoin"],
    &["enable_mergejoin", "enable_nestloop", "enable_indexscan", "enable_indexonlyscan", "enable_bitmapscan"],
    &["enable_hashjoin", "enable_nestloop"],
    &["enable_hashjoin", "enable_mergejoin", "enable_indexscan", "enable_indexonlyscan", "enable_bitmapscan"],
    &["enable_hashjoin", "enable_mergejoin", "enable_bitmapscan"],
    &["enable_nestloop"],
    &["enable_hashjoin"],
    &["enable_hashjoin", "enable_mergejoin"],
    &["enable_material", "enable_memoize"],
    &["enable_hashagg"],
    &["enable_sort", "enable_incremental_sort"],
    &["enable_indexscan", "enable_indexonlyscan", "enable_bitmapscan"],
];

/// The switches a rung turns on first, the session's own `SET enable_hashjoin = off` among them: they are costs, and the
/// one plan Gravity takes may need the method they price out (tcop's `REPLAN_DEFAULTS`).
#[cfg(not(test))]
const METHODS: &[&str] = &[
    "enable_seqscan",
    "enable_indexscan",
    "enable_indexonlyscan",
    "enable_bitmapscan",
    "enable_tidscan",
    "enable_sort",
    "enable_incremental_sort",
    "enable_hashagg",
    "enable_material",
    "enable_memoize",
    "enable_nestloop",
    "enable_mergejoin",
    "enable_hashjoin",
];

/// A refused `stmt` may run under another plan (`GetAdmittedPlan`). A plain read always: the order of its rows, and which
/// of them a LIMIT keeps, is the plan's wherever no ORDER BY settles it, as in PostgreSQL.
pub fn replannable(stmt: &PlannedStmt<'_>) -> bool {
    plain_read(stmt) || replannable_write(stmt) || replannable_lock(stmt)
}

/// `stmt` is a SELECT that locks rows, and which rows it returns and locks is no plan's choice: no LIMIT. Their order is
/// the plan's where no ORDER BY sets it, as in PostgreSQL.
pub fn replannable_lock(stmt: &PlannedStmt<'_>) -> bool {
    stmt.commandType == CmdType::CMD_SELECT && !stmt.rowMarks.is_nil() && !stmt.hasModifyingCTE && order_free(stmt) && !sub_cte(stmt)
}

/// `stmt` writes, and no part of what it writes is picked by its rows' order, which is the plan's: no ON CONFLICT (the
/// first row of a key) and no LIMIT.
pub fn replannable_write(stmt: &PlannedStmt<'_>) -> bool {
    let write = matches!(stmt.commandType, CmdType::CMD_INSERT | CmdType::CMD_UPDATE | CmdType::CMD_DELETE | CmdType::CMD_MERGE);
    (write || stmt.hasModifyingCTE) && order_free(stmt)
}

fn order_free(stmt: &PlannedStmt<'_>) -> bool {
    let ordered = |n: Node<'_>| n.as_limit().is_some() || n.as_modify_table().is_some_and(|m| m.onConflictAction != 0);
    stmt.utilityStmt.is_none() && !stmt.planTree.into_iter().chain(stmt.subplans.iter().flatten()).any(|n| holds(n, &ordered))
}

/// A CTE read inside a subplan: its rows at a recheck are the old version's in PostgreSQL, the newest one's here (lowerv4
/// lockrows `sub_cte`), so no plan is looked for that would hand them out.
fn sub_cte(stmt: &PlannedStmt<'_>) -> bool {
    stmt.subplans.iter().flatten().any(|n| holds(n, &|n| n.as_cte_scan().is_some()))
}

fn holds(n: Node<'_>, is: &dyn Fn(Node<'_>) -> bool) -> bool {
    let list = n.as_append().map(|a| &a.appendplans).or_else(|| n.as_merge_append().map(|a| &a.mergeplans));
    is(n)
        || list.is_some_and(|l| l.iter().any(|n| holds(n, is)))
        || n.as_subquery_scan().and_then(|s| s.subplan).is_some_and(|n| holds(n, is))
        || n.as_plan().is_some_and(|p| p.lefttree.is_some_and(|n| holds(n, is)) || p.righttree.is_some_and(|n| holds(n, is)))
}

/// A plan of the very query `refused` was built from. Bind may be long past: since then the source may have been rewritten for
/// another role, row_security or search_path, or invalidated, and a plan of that query would write other rows. `None` then.
pub(crate) fn build_instead(
    h: CachedPlanSourceHandle,
    refused: CachedPlanHandle,
    params: ParamListHandle,
    queryEnv: QueryEnvHandle,
) -> PgResult<Option<CachedPlanHandle>> {
    if !CachedPlanSourceLives(h) {
        return Ok(None);
    }
    let rewrites = with_source(h, |src| src.rewrites);
    let role = miscinit::GetUserId();
    // A function body the planner inlines is rewritten for the role planning.
    let same = refused.is_null()
        || with_cache(|pc| {
            let p = plan_mut(pc, refused);
            p.source == h && p.rewrites == rewrites && (!p.depends_on_role || p.plan_role_id == role)
        });
    if !same || CachedPlanSourceRequiresReanalysis(h)? {
        return Ok(None);
    }
    let plan = BuildCachedPlan(h, params, queryEnv)?;
    // Invalidated in between, the source was analyzed again for this plan.
    if with_cache(|pc| plan_mut(pc, plan).rewrites) == rewrites {
        return Ok(Some(plan));
    }
    with_cache(|pc| plan_mut(pc, plan).refcount += 1);
    ReleaseCachedPlan(plan);
    Ok(None)
}

/// A plan of `h`'s statement that reads a recursion without an end before a table that may spare it (union_first.rs) adds
/// that wait, unless the plan it stands in for, `refused` or without its handle the planner's own, has no end itself.
pub(crate) fn adds_wait(h: CachedPlanSourceHandle, refused: CachedPlanHandle, params: ParamListHandle, queryEnv: QueryEnvHandle) -> PgResult<bool> {
    let endless = |plan: CachedPlanHandle| match CachedPlanStmtList(plan) {
        [own] => union_first::never_ends(own),
        _ => Ok(false),
    };
    if !refused.is_null() {
        return Ok(!endless(refused)?);
    }
    let rung = with_source(h, |src| src.rung.take());
    let own = build_instead(h, refused, params, queryEnv);
    with_source(h, |src| src.rung = rung);
    let Some(own) = own? else { return Ok(true) };
    with_cache(|pc| plan_mut(pc, own).refcount += 1);
    let ends = endless(own).map(|e| !e);
    ReleaseCachedPlan(own);
    ends
}

/// Whose plan is looked for.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Search {
    /// A write's or a locking read's: the source keeps the rung found.
    Write,
    /// A plain read's: the rung found is only the first one tried the next time its plan is refused, as other arguments
    /// may do best with the plan the planner prefers.
    Read,
    /// A cursor's plain read: its source's other executions take every row, under the plan they had.
    Cursor,
}

/// What the last search for a read gave: a statement without a source of its own (a simple Query, a DECLARE) comes with a
/// new one each time, and a search builds a plan a rung.
pub(crate) struct Tried {
    /// The text, the statement's place in it, who reads its rows.
    query: u64,
    /// The rung taken, tried first while `at` holds.
    rung: Option<u8>,
    /// Searches in a row that found none: two, and no other is made while `at` holds.
    none: u8,
    at: (Oid, u64, u64),
}

const TRIED: usize = 128;

fn tried_now() -> (Oid, u64, u64) {
    (miscinit::GetUserId(), l2cache::view_moves(), guc::store::plan_settings_fingerprint())
}

/// The cheapest plan of `h`'s one statement, built for `params` as the refused plan was, that `admit` takes; `None` when it
/// takes none. The caller's pin on it is its own; a refused plan that is the source's own gives up its slot to it.
/// `reader`: who reads the rows, as `admit` asks it. A write none of whose plans is taken is asked about once more, with
/// `admit`'s last argument set: the plan it had first, then the cheapest.
pub fn GetAdmittedPlan(
    h: CachedPlanSourceHandle,
    params: ParamListHandle,
    queryEnv: QueryEnvHandle,
    refused: CachedPlanHandle,
    search: Search,
    reader: u8,
    admit: &mut dyn FnMut(CachedPlanHandle, &'static PlannedStmt<'static>, bool) -> PgResult<bool>,
) -> PgResult<Option<CachedPlanHandle>> {
    if !CachedPlanSourceLives(h) {
        return Ok(None);
    }
    let generic = !refused.is_null() && CachedPlanIsSourceGeneric(refused);
    // the plan kept for these very arguments
    let own = generic || !refused.is_null() && unnamed::matching_plan(h, params) == Some(refused);
    let bound = if generic { ParamListHandle::NULL } else { params };
    let kept = with_source(h, |src| src.rung);
    let mut plans: Vec<(f64, usize, CachedPlanHandle)> = Vec::with_capacity(RUNGS.len());
    let query = with_source(h, |src| {
        use core::hash::{Hash, Hasher};
        let mut hash = std::collections::hash_map::DefaultHasher::new();
        (src.query_string, src.raw_parse_tree.map_or(0, |raw| raw.stmt_location), reader).hash(&mut hash);
        hash.finish()
    });
    let at = tried_now();
    let mut cut_short = false;
    let tried = match search {
        Search::Write => None,
        _ => with_cache(|pc| pc.read_rungs.iter().find(|t| t.query == query && t.at == at).map(|t| (t.rung, t.none))),
    };
    if matches!(tried, Some((_, 2..))) {
        return Ok(None);
    }
    let mut first: Option<bool> = None;
    const NO_RUNG: usize = RUNGS.len();
    let mut search_in = |rungs: core::ops::Range<usize>| -> PgResult<Option<usize>> {
        for rung in rungs {
            with_source(h, |src| src.rung = Some(rung as u8).filter(|_| rung < NO_RUNG));
            // The rungs built so far are still plans of the refused one's query.
            let Some(plan) = build_instead(h, refused, bound, queryEnv)? else {
                cut_short = true;
                break;
            };
            with_cache(|pc| {
                let saved = source_mut(pc, h).is_saved;
                let p = plan_mut(pc, plan);
                p.refcount += 1;
                p.is_saved = saved;
                plans.push((cached_plan_cost(p.stmt_list, false), rung, plan));
            });
        }
        let last = plans.last().is_some_and(|p| p.1 == NO_RUNG);
        plans.sort_by(|a, b| (a.1 != NO_RUNG).cmp(&(b.1 != NO_RUNG)).then(a.0.total_cmp(&b.0)));
        for (i, &(_, rung, plan)) in plans.iter().enumerate() {
            if let [stmt] = CachedPlanStmtList(plan) {
                // asked of a recursion's plan alone, and once: the refused plan answers for every rung
                if rung != NO_RUNG && union_first::reads_first(stmt)? {
                    if first.is_none() {
                        first = Some(adds_wait(h, refused, bound, queryEnv)?);
                    }
                    if first == Some(true) {
                        continue;
                    }
                }
                if admit(plan, stmt, last)? {
                    return Ok(Some(i));
                }
            }
        }
        Ok(None)
    };
    let mut look = || {
        if let Some((Some(rung), _)) = tried {
            if let Some(i) = search_in(rung as usize..rung as usize + 1)? {
                return Ok(Some(i));
            }
        }
        let found = search_in(0..RUNGS.len())?;
        if found.is_some() || search != Search::Write {
            return Ok(found);
        }
        search_in(NO_RUNG..NO_RUNG + 1)
    };
    let found = if search == Search::Cursor { read_whole(look) } else { look() };
    let chosen = found.as_ref().ok().copied().flatten().map(|i| plans.swap_remove(i));
    with_source(h, |src| src.rung = chosen.filter(|_| search == Search::Write).map_or(kept, |c| Some(c.1 as u8).filter(|_| c.1 < NO_RUNG)));
    for (_, _, plan) in plans {
        ReleaseCachedPlan(plan);
    }
    found?;
    if search != Search::Write && !cut_short {
        let (rung, none) = match &chosen {
            Some(c) => (Some(c.1 as u8), 0),
            None => (None, tried.map_or(0, |t| t.1) + 1),
        };
        with_cache(|pc| {
            pc.read_rungs.retain(|t| t.query != query);
            if pc.read_rungs.len() == TRIED {
                pc.read_rungs.remove(0);
            }
            pc.read_rungs.push(Tried { query, rung, none, at }); // alloc: Cold
        });
    }
    let Some((cost, _, plan)) = chosen else { return Ok(None) };
    if own && search != Search::Cursor {
        let replaced = with_cache(|pc| {
            if !plan_mut(pc, plan).is_valid {
                return false;
            }
            let src = source_mut(pc, h);
            if !src.is_valid || src.gplan != Some(refused) {
                return false;
            }
            src.gplan = Some(plan);
            if src.binding.is_none() {
                src.generic_cost = cost;
            }
            plan_mut(pc, plan).refcount += 1;
            true
        });
        if replaced {
            ReleaseCachedPlan(refused);
        }
    }
    Ok(Some(plan))
}

/// `plan` run under the switches of rung `rung`, for the planner alone.
#[cfg(not(test))]
pub(crate) fn under<R>(rung: Option<u8>, plan: impl FnOnce() -> PgResult<R>) -> PgResult<R> {
    let Some(names) = rung.and_then(|r| RUNGS.get(r as usize)) else { return plan() };
    let nest = guc::NewGUCNestLevel();
    let planned = (|| {
        let on = METHODS.iter().filter(|n| !names.contains(n)).map(|n| (n, "on"));
        for (name, value) in on.chain(names.iter().map(|n| (n, "off"))) {
            guc::set_config_option(name, Some(value), types_guc::PGC_USERSET, types_guc::PGC_S_SESSION, guc::GUC_ACTION_SAVE, true, ERROR, false)?;
        }
        plan()
    })();
    guc::AtEOXact_GUC(false, nest);
    planned
}

/// `plan` with a cursor's query planned as one read to its end is: that plan is likelier to have a program.
#[cfg(not(test))]
fn read_whole<R>(plan: impl FnOnce() -> PgResult<R>) -> PgResult<R> {
    let nest = guc::NewGUCNestLevel();
    let planned = guc::set_config_option("cursor_tuple_fraction", Some("1"), types_guc::PGC_USERSET, types_guc::PGC_S_SESSION, guc::GUC_ACTION_SAVE, true, ERROR, false).and_then(|_| plan());
    guc::AtEOXact_GUC(false, nest);
    planned
}

#[cfg(test)]
fn read_whole<R>(plan: impl FnOnce() -> PgResult<R>) -> PgResult<R> {
    plan()
}

/// The unit tests' planner reads the rung itself: they hold no GUC tables.
#[cfg(test)]
pub(crate) fn under<R>(rung: Option<u8>, plan: impl FnOnce() -> PgResult<R>) -> PgResult<R> {
    tests::PLANNER_RUNG.set(rung);
    let r = plan();
    tests::PLANNER_RUNG.set(None);
    r
}
