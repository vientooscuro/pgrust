//! When a lowering may move a recheck it has no form for to run time (lowerv4 rerun/epq/at_run.rs). A write or row lock the
//! callers plan again after a refusal (plancache `replannable`) may have a real recheck under another plan, so it moves only
//! where the search found none and asks once more (`admit_last`); any other statement has the one plan.
use std::cell::Cell;

use gravity_entry_seams::BindOutcome;
use types_error::PgResult;
use types_nodes::plannodes::PlannedStmt;

thread_local! {
    /// The admission running is the search's last question.
    static LAST: Cell<bool> = const { Cell::new(false) };
    /// The plan last admitted so: its start may lower it again, its program gone from the memo.
    static GRANTED: Cell<Option<Plan>> = const { Cell::new(None) };
}

/// A plan told from another: its address (never followed), which a later plan may take again, its cost and its place in the
/// message.
type Plan = (usize, u64, i32);

fn plan(pstmt: &PlannedStmt<'_>) -> Plan {
    let cost = pstmt.planTree.and_then(|n| n.as_plan()).map_or(0, |p| p.total_cost.to_bits());
    (core::ptr::from_ref(pstmt) as usize, cost, pstmt.stmt_len)
}

/// `admit`, the search's last question about `pstmt`.
pub(crate) fn ask(pstmt: &PlannedStmt<'_>, admit: impl FnOnce() -> PgResult<BindOutcome>) -> PgResult<BindOutcome> {
    struct Out(bool);
    impl Drop for Out {
        fn drop(&mut self) {
            LAST.set(self.0);
        }
    }
    let _out = Out(LAST.replace(true));
    let r = admit();
    if matches!(r, Ok(BindOutcome::Bound(true))) {
        GRANTED.set(Some(plan(pstmt)));
    }
    r
}

/// Whether the lowering of `pstmt` running now may move a recheck to run time.
pub(crate) fn may_move(pstmt: &PlannedStmt<'_>) -> bool {
    LAST.get() || GRANTED.get() == Some(plan(pstmt)) || !plancache::replannable(pstmt)
}
