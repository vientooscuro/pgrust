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
    /// The plan last admitted so (its address, never followed): its start may lower it again, its program gone from the memo.
    static GRANTED: Cell<usize> = const { Cell::new(0) };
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
        GRANTED.set(core::ptr::from_ref(pstmt) as usize);
    }
    r
}

/// Whether the lowering of `pstmt` running now may move a recheck to run time.
pub(crate) fn may_move(pstmt: &PlannedStmt<'_>) -> bool {
    LAST.get() || GRANTED.get() == core::ptr::from_ref(pstmt) as usize || !plancache::replannable(pstmt)
}
