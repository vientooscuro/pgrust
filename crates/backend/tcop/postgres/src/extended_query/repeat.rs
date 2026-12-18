//! Only the current unnamed SELECT is addressable by Bind. A new Parse
//! can move a recent source back into that slot after checking the exact
//! SQL and parameter OIDs. Each execution still acquires its own snapshot.

use core::cell::RefCell;
use std::collections::VecDeque;

use plancache::CachedPlanSourceHandle;
use types_core::{
    BOOLOID, BPCHAROID, BYTEAOID, CHAROID, FLOAT4OID, FLOAT8OID, INT2OID, INT4OID, INT8OID,
    INTERVALOID, JSONBOID, JSONOID, NUMERICOID, OIDOID, Oid, TEXTOID, UUIDOID, VARCHAROID,
};
use types_error::PgResult;
use types_nodes::{Node, nodes_enums::CmdType, parsenodes::Query};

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
            gucs: guc::store::store_mutation_count(),
            catalog: l2cache::view_moves(),
            plans: plancache::PlanCacheInvalCounter(),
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
const INACTIVE: usize = 15;
const PLAN_BYTES: usize = 128 * 1024;
const TOTAL_BYTES: usize = 896 * 1024;

thread_local! {
    static PREVIOUS: RefCell<Option<Previous>> = const { RefCell::new(None) };
    static RECENT: RefCell<VecDeque<Previous>> = const { RefCell::new(VecDeque::new()) };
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
    for entry in RECENT.with(RefCell::take) {
        plancache::DropCachedPlan(entry.source);
    }
}

pub(super) fn keep(source: CachedPlanSourceHandle) -> bool {
    let Some(mut prev) = PREVIOUS.with(RefCell::take) else { return false };
    if prev.source != source || xact::IsAbortedTransactionBlockState()
        || !enabled() || prev.env != Environment::current()
    {
        return false;
    }
    let Some(size) = plancache::CachedPlanIdleBytes(source).filter(|&n| n <= PLAN_BYTES) else {
        return false;
    };
    prev.bytes = size;
    let Some(mut charged) = RECENT.with(|entries| {
        let mut entries = entries.borrow_mut();
        if entries.is_empty() && entries.try_reserve_exact(INACTIVE).is_err() {
            return None;
        }
        Some(size + entries.iter().map(|p| p.bytes).sum::<usize>())
    }) else { return false };
    // A single large plan may displace several small ones. Release their
    // portals with no borrow across the drop.
    loop {
        let old = RECENT.with(|entries| {
            let mut entries = entries.borrow_mut();
            if entries.len() == INACTIVE || charged > TOTAL_BYTES {
                entries.pop_front()
            } else {
                None
            }
        });
        let Some(old) = old else { break };
        charged -= old.bytes;
        plancache::DropCachedPlan(old.source);
    }
    RECENT.with(|entries| entries.borrow_mut().push_back(prev));
    true
}

fn restore(sql: &str, declared: &[Oid]) -> Option<CachedPlanSourceHandle> {
    let found = RECENT.with(|entries| {
        let mut entries = entries.borrow_mut();
        let i = entries.iter().rposition(|p| p.sql_len == sql.len() && p.declared == declared
            && plancache::CachedPlanQueryString(p.source) == sql)?;
        entries.remove(i)
    })?;
    // No fallible operation between replacing the active slot and installing
    // its new handle. A failed revalidation below discards the new source.
    super::replace_unnamed_stmt();
    let source = found.source;
    PREVIOUS.with(|p| *p.borrow_mut() = Some(found));
    super::UNNAMED_STMT_PSRC.set(Some(source));
    Some(source)
}

fn enabled() -> bool {
    guc_tables::vars::plan_cache_mode.read() == guc_tables::consts::PLAN_CACHE_MODE_AUTO
        && !guc_tables::backing::log_parser_stats()
        && !guc_tables::backing::log_planner_stats()
        && !guc_tables::backing::Debug_print_parse()
        && !guc_tables::backing::Debug_print_rewritten()
        && !guc_tables::backing::Debug_print_plan()
}

// A new Parse must re-evaluate input functions such as 'now'::timestamp
// or 'name'::regclass. Only admit constants with context-free input.
struct UnsafeLiteral;

impl<'a> nodes_core::NodeWalker<'a> for UnsafeLiteral {
    fn visit(&mut self, node: Node<'a>) -> PgResult<bool> {
        if let Some(q) = node.as_query() {
            return self.visit_query_ref(q);
        }
        if let Some(c) = node.as_const() {
            return Ok(!c.constisnull
                && !matches!(
                    c.consttype,
                    BOOLOID
                        | BYTEAOID
                        | CHAROID
                        | INT2OID
                        | INT4OID
                        | INT8OID
                        | OIDOID
                        | FLOAT4OID
                        | FLOAT8OID
                        | NUMERICOID
                        | TEXTOID
                        | BPCHAROID
                        | VARCHAROID
                        | JSONOID
                        | JSONBOID
                        | UUIDOID
                        | INTERVALOID
                ));
        }
        nodes_core::expression_tree_walker(node, self)
    }

    fn visit_query_ref(&mut self, q: &'a Query<'a>) -> PgResult<bool> {
        nodes_core::query_tree_walker(q, self, 0)
    }
}

pub(super) fn remember(source: CachedPlanSourceHandle, declared: &[Oid]) -> PgResult<()> {
    if !enabled() || declared.len() > 64 || plancache::CachedPlanNumParams(source) > 64 {
        return Ok(());
    }
    let [q] = plancache::CachedPlanQueryList(source) else { return Ok(()) };
    if q.commandType != CmdType::CMD_SELECT
        || !q.canSetTag
        || q.utilityStmt.is_some()
        || q.hasModifyingCTE
        || q.hasForUpdate
        || !q.rowMarks.is_nil()
        || nodes_core::query_tree_walker(q, &mut UnsafeLiteral, 0)?
    {
        return Ok(());
    }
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
    if !ok { clear() }
    Ok(ok)
}
