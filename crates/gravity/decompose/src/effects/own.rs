//! What a table runs over a new row outside the statement's plan: its CHECKs, generated columns, index expressions and
//! predicates, the WHEN of its triggers (`Facts::row_exprs`).
use gravity_program::ArenaRef;

use crate::catalog::Facts;

/// None of `relid`'s own expressions may read a table: no VOLATILE call but a call-local one (`Found::acts_past_call`), no
/// user code, whose own calls the walk does not see (`Found::may_write`). False when the facts cannot read them all.
pub fn own_exprs_apart(facts: &dyn Facts, arena: ArenaRef, relid: u32) -> bool {
    let mut apart = true;
    let read = facts.row_exprs(relid, &mut |n| {
        let f = crate::rerun::of_expr_alone(facts, arena, n);
        apart &= !f.acts_past_call && !f.may_write;
    });
    read && apart
}
