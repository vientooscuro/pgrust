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

/// A plan told from another by what it says, so a copy of it (EXPLAIN ANALYZE's, COPY's) keeps its grant: its cost, its
/// place in the message and a hash of its nodes' text.
type Plan = (u64, i32, u128);

fn cost(pstmt: &PlannedStmt<'_>) -> (u64, i32) {
    (pstmt.planTree.and_then(|n| n.as_plan()).map_or(0, |p| p.total_cost.to_bits()), pstmt.stmt_len)
}

/// `None`: a node without a text.
fn plan(pstmt: &PlannedStmt<'_>) -> Option<Plan> {
    let ctx = gravity_hosts::scratch::NodeScratch::new("GravityLastResort");
    let mut h = gravity_abi::hash::Mix128::new();
    for n in pstmt.planTree.into_iter().chain(pstmt.subplans.iter().flatten()) {
        let t = outfuncs::nodeToString(ctx.mcx(), n).ok()?;
        t.as_str().as_bytes().chunks(8).for_each(|c| h.word(c.iter().fold(c.len() as u64, |w, &b| w << 8 | u64::from(b))));
    }
    let (c, len) = cost(pstmt);
    Some((c, len, h.key128()))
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
        GRANTED.set(plan(pstmt));
    }
    r
}

/// Whether the lowering of `pstmt` running now may move a recheck to run time.
pub(crate) fn may_move(pstmt: &PlannedStmt<'_>) -> bool {
    let granted = || GRANTED.get().is_some_and(|g| (g.0, g.1) == cost(pstmt) && plan(pstmt) == Some(g));
    LAST.get() || !plancache::replannable(pstmt) || granted()
}
