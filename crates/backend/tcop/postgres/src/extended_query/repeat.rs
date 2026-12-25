//! Only the current unnamed SELECT is addressable by Bind. A new Parse
//! can move a recent source back into that slot after checking the exact
//! SQL and parameter OIDs. Each execution still acquires its own snapshot.

use core::cell::RefCell;
use std::collections::VecDeque;

use plancache::CachedPlanSourceHandle;
use types_core::Oid;
use types_error::PgResult;
use types_nodes::nodes_enums::CmdType;

#[derive(PartialEq)]
struct Environment {
    user: (Oid, i32),
    gucs: u64,
    catalog: u64,
    plans: u64,
}

impl Environment {
    fn current() -> Self {
        Self {
            user: miscinit::GetUserIdAndSecContext(),
            gucs: guc::store::plan_settings_fingerprint(),
            catalog: l2cache::view_moves(),
            plans: plancache::PlanCacheKeptCounter(),
        }
    }
}

struct Previous {
    source: CachedPlanSourceHandle,
    declared: Vec<Oid>,
    env: Environment,
    sql_len: usize,
    bytes: usize,
}

// The active unnamed statement is always separate. Charge each inactive
// plan again when parking it: a new binding can change its footprint.
const INACTIVE: usize = 31;
// A wide application statement (an OzmaDB view: tens of kilobytes of SQL) parks from 0.2 MB (the median of 265 heavy
// views) to 5 MB; at 128 KiB none of them was ever kept, so a session that alternates two statements (a pooled request:
// a version check, then the view) parsed and planned the view anew every time.
pub(crate) const PLAN_BYTES: usize = 16 * 1024 * 1024;
pub(crate) const TOTAL_BYTES: usize = 48 * 1024 * 1024;

#[derive(Default)]
struct Recent {
    slots: VecDeque<Previous>,
    bytes: usize,
}

impl Recent {
    fn remove(&mut self, i: usize) -> Previous {
        let prev = self.slots.remove(i).expect("resident plan");
        self.bytes -= prev.bytes;
        prev
    }

    /// The oldest, past the bounds and what is let through over them (`more` slots, `bytes`).
    fn excess(&mut self, more: usize, bytes: usize) -> Option<CachedPlanSourceHandle> {
        (self.slots.len() > INACTIVE + more || self.bytes > TOTAL_BYTES + bytes).then(|| self.remove(0).source)
    }
}

thread_local! {
    static PREVIOUS: RefCell<Option<Previous>> = const { RefCell::new(None) };
    static RECENT: RefCell<Recent> = const {
        RefCell::new(Recent { slots: VecDeque::new(), bytes: 0 })
    };
}

pub(super) fn clear() {
    PREVIOUS.with(|prev| *prev.borrow_mut() = None);
}

/// Teardown has already destroyed the plan cache. Never touch its handles.
pub(super) fn forget() {
    clear();
    RECENT.with(|r| drop(r.take()));
}

pub(super) fn trim() {
    // Dropping a plan also releases its parked portal. Do it out of borrow.
    for entry in RECENT.with(RefCell::take).slots {
        plancache::DropCachedPlan(entry.source);
    }
}

pub(super) fn keep(source: CachedPlanSourceHandle) -> bool {
    let Some(mut prev) = PREVIOUS.with(RefCell::take) else { return false };
    // An aborted block is no reason to drop it: a statement that fails while it runs (a row its expressions reject)
    // was parsed and planned like any other. The rollback's invalidations and settings still reach `try_parse`'s
    // environment and revalidation checks before the source is used again.
    if prev.source != source || !enabled() || prev.env != Environment::current() {
        return false;
    }
    let Some(size) = plancache::CachedPlanIdleBytes(source).filter(|&n| n <= PLAN_BYTES) else {
        return false;
    };
    prev.bytes = size;
    let kept = RECENT.with(|recent| {
        let mut r = recent.borrow_mut();
        if r.slots.try_reserve(1).is_err() {
            return false;
        }
        r.slots.push_back(prev);
        r.bytes += size;
        true
    });
    // What one statement displaces goes after the reply (`settle`); several under one Sync do not pile up.
    drop_excess(1, PLAN_BYTES);
    kept
}

/// The statements over the bounds, dropped off the client's latency.
pub(crate) fn settle() {
    drop_excess(0, 0);
}

fn drop_excess(more: usize, bytes: usize) {
    // An incoming plan can displace several small ones. Never hold a
    // cache borrow while releasing a plan and its parked portal.
    while let Some(old) = RECENT.with(|recent| recent.borrow_mut().excess(more, bytes)) {
        plancache::DropCachedPlan(old);
    }
}

fn restore(sql: &str, declared: &[Oid]) -> Option<CachedPlanSourceHandle> {
    let found = RECENT.with(|recent| {
        let mut r = recent.borrow_mut();
        let i = r.slots.iter().rposition(|p| {
            p.sql_len == sql.len() && p.declared == declared
                && plancache::CachedPlanQueryString(p.source) == sql
        })?;
        Some(r.remove(i))
    })?;
    // No fallible operation between replacing the active slot and installing
    // its new handle. A failed revalidation below discards the new source.
    super::replace_unnamed_stmt();
    let source = found.source;
    PREVIOUS.with(|p| *p.borrow_mut() = Some(found));
    super::UNNAMED_STMT_PSRC.set(Some(source));
    Some(source)
}

pub(super) fn enabled() -> bool {
    guc_tables::vars::plan_cache_mode.read() == guc_tables::consts::PLAN_CACHE_MODE_AUTO
        && !guc_tables::backing::log_parser_stats()
        && !guc_tables::backing::log_planner_stats()
        && !guc_tables::backing::Debug_print_parse()
        && !guc_tables::backing::Debug_print_rewritten()
        && !guc_tables::backing::Debug_print_plan()
}

pub(super) fn remember(source: CachedPlanSourceHandle, declared: &[Oid]) -> PgResult<()> {
    if !enabled() || declared.len() > 64 || plancache::CachedPlanNumParams(source) > 64 {
        return Ok(());
    }
    // A source that still reads another backend's trees passed these checks there (`CachedPlanSharedSelect`).
    if !plancache::CachedPlanSharedSelect(source) {
        let [q] = plancache::CachedPlanQueryList(source)? else { return Ok(()) };
        if q.commandType != CmdType::CMD_SELECT
            || !q.canSetTag
            || q.utilityStmt.is_some()
            || q.hasModifyingCTE
            || q.hasForUpdate
            || !q.rowMarks.is_nil()
            || plancache::QueryHasSessionLiteral(q)?
        {
            return Ok(());
        }
    }
    plancache::MarkCachedPlanReparsed(source);
    let entry = Previous {
        source,
        declared: declared.to_vec(),
        env: Environment::current(),
        sql_len: plancache::CachedPlanQueryString(source).len(),
        bytes: 0,
    };
    PREVIOUS.with(|prev| *prev.borrow_mut() = Some(entry));
    Ok(())
}

/// A named prepared statement whose Bind may take its source's bound plan (`plancache::GetBoundPlan`): a valid saved
/// read-only SELECT. Drivers that prepare (Npgsql from a statement's fifth use) bind the same arguments again and again;
/// without this every Bind planned a fresh custom plan (PostgreSQL's own behaviour), a quarter of the server's CPU under
/// a pooled OzmaDB load. The plan is the source's own slot under its own invalidation and lock checks, so a changed
/// argument, statistic, schema or setting plans again as before.
pub(super) fn bindable(source: CachedPlanSourceHandle) -> bool {
    if !enabled() || !plancache::CachedPlanIsValid(source) || plancache::CachedPlanNumParams(source) > 64 {
        return false;
    }
    if plancache::CachedPlanSharedSelect(source) {
        return true;
    }
    let Ok([q]) = plancache::CachedPlanQueryList(source) else { return false };
    q.commandType == CmdType::CMD_SELECT && q.canSetTag && q.utilityStmt.is_none() && !q.hasModifyingCTE && !q.hasForUpdate
        && q.rowMarks.is_nil() && !q.hasRowSecurity
}

/// A source another backend may copy (`super::shared`): what `remember` and `bindable` accept together. Row security
/// and literals with context-dependent input are this session's own.
pub(super) fn shareable(source: CachedPlanSourceHandle) -> bool {
    if !bindable(source) {
        return false;
    }
    if plancache::CachedPlanSharedSelect(source) {
        return true;
    }
    let Ok([q]) = plancache::CachedPlanQueryList(source) else { return false };
    matches!(plancache::QueryHasSessionLiteral(q), Ok(false))
}

pub(super) fn current(source: CachedPlanSourceHandle) -> bool {
    PREVIOUS.with(|prev| {
        prev.borrow()
            .as_ref()
            .is_some_and(|p| p.source == source && p.env == Environment::current() && enabled())
    })
}

pub(super) fn try_parse(sql: &str, declared: &[Oid]) -> PgResult<bool> {
    if xact::IsAbortedTransactionBlockState() {
        return Ok(false);
    }
    let current_match = super::UNNAMED_STMT_PSRC.get().filter(|&source| {
        PREVIOUS.with(|prev| {
            prev.borrow().as_ref().is_some_and(|p| p.source == source && p.declared == declared)
        }) && plancache::CachedPlanQueryString(source) == sql
    });
    let Some(source) = current_match.or_else(|| restore(sql, declared)) else {
        return Ok(false);
    };

    // Snapshot acquisition and relation locks can both deliver invalidations.
    // A fresh Parse is free to return a new row descriptor after DDL, unlike
    // the fixed-result reanalysis of an existing prepared statement.
    let snap = snapmgr::GetTransactionSnapshot()?;
    snapmgr::PushActiveSnapshot(&snap)?;
    let ok = current(source) && plancache::TryLockCachedQuery(source)? && current(source);
    snapmgr::PopActiveSnapshot()?;
    if ok {
        plancache::RestartCachedPlan(source);
    } else {
        clear();
    }
    Ok(ok)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A statement over the bounds stays until the reply is out; a second one, or a second one's bytes, does not.
    #[test]
    fn what_a_statement_displaces_waits_for_the_reply() {
        let entry = |n: usize, bytes| Previous {
            source: CachedPlanSourceHandle(n as u64 + 1),
            declared: Vec::new(),
            env: Environment { user: (0, 0), gucs: 0, catalog: 0, plans: 0 },
            sql_len: 0,
            bytes,
        };
        let filled = |n: usize, bytes: usize| Recent { slots: (0..n).map(|i| entry(i, bytes)).collect(), bytes: n * bytes };
        assert!(filled(INACTIVE + 1, 1).excess(1, PLAN_BYTES).is_none());
        assert_eq!(filled(INACTIVE + 1, 1).excess(0, 0), Some(CachedPlanSourceHandle(1)), "the oldest goes after the reply");
        assert_eq!(filled(INACTIVE + 2, 1).excess(1, PLAN_BYTES), Some(CachedPlanSourceHandle(1)));
        assert!(filled(4, PLAN_BYTES).excess(1, PLAN_BYTES).is_none());
        assert!(filled(4, PLAN_BYTES).excess(0, 0).is_some());
        assert!(filled(5, PLAN_BYTES).excess(1, PLAN_BYTES).is_some());
    }
}
